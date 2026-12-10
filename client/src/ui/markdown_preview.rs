//! 原生 GPUI Markdown 富文本预览与目录大纲（TOC）视图组件。
//!
//! 解析与代码块高亮全部在后台线程池执行，主线程仅基于虚拟化 `gpui::list`
//! 与预计算扁平样式区间进行零阻塞渲染。

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use githalo::i18n::{is_zh, tr};
use githalo::markdown::{
    self, CalloutKind, HighlightedCodeLine, MarkdownBlock, MarkdownDocument, RichText, TableAlign,
    TocEntry,
};
use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, Div, ElementId, EventEmitter, FontStyle,
    FontWeight, HighlightStyle, InteractiveText, ListAlignment, ListOffset, ListState, ObjectFit,
    ScrollHandle, SharedString, StrikethroughStyle, StyledImage, StyledText, Task, TextAlign,
    UnderlineStyle, WeakEntity, Window, canvas, div, fill, img, list, point, prelude::*, px, rems,
    rgb, rgba, size,
};

use super::components::*;
use super::history::mono_font;

pub(super) enum MarkdownPreviewEvent {
    OpenLink { raw_url: String },
    HoverLink { hint: Option<String> },
    ToggleToc,
}

pub(super) struct MarkdownPreview {
    path: PathBuf,
    worktree_root: Option<PathBuf>,
    source_text: String,
    doc: Arc<MarkdownDocument>,
    has_loaded_once: bool,
    parsing: bool,
    generation: u64,
    parse_task: Option<Task<()>>,
    list_state: ListState,
    toc_visible: bool,
    toc_scroll: ScrollHandle,
    active_toc_block: Option<usize>,
    pending_anchor: Option<String>,
    copied_block: Option<usize>,
    copy_reset_task: Option<Task<()>>,
    last_hover_hint: Option<String>,
}

impl EventEmitter<MarkdownPreviewEvent> for MarkdownPreview {}

impl MarkdownPreview {
    pub(super) fn new(
        path: PathBuf,
        worktree_root: Option<PathBuf>,
        initial_text: String,
        toc_visible: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let list_state = ListState::new(0, ListAlignment::Top, px(360.));
        let weak = cx.weak_entity();
        list_state.set_scroll_handler(move |event, _, cx| {
            let visible_start = event.visible_range.start;
            let _ = weak.update(cx, |this, cx| {
                this.sync_active_toc_from_scroll(visible_start, cx);
            });
        });

        let mut this = Self {
            path,
            worktree_root,
            source_text: initial_text,
            doc: Arc::new(MarkdownDocument::default()),
            has_loaded_once: false,
            parsing: true,
            generation: 0,
            parse_task: None,
            list_state,
            toc_visible,
            toc_scroll: ScrollHandle::new(),
            active_toc_block: None,
            pending_anchor: None,
            copied_block: None,
            copy_reset_task: None,
            last_hover_hint: None,
        };
        this.schedule_parse(0, cx);
        this
    }

    pub(super) fn matches_source(&self, source: &str) -> bool {
        self.source_text == source
    }

    pub(super) fn toc_count(&self) -> usize {
        self.doc.toc.len()
    }

    pub(super) fn set_toc_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.toc_visible != visible {
            self.toc_visible = visible;
            cx.notify();
        }
    }

    pub(super) fn set_pending_anchor(&mut self, anchor: Option<String>, cx: &mut Context<Self>) {
        let Some(anchor) = anchor else {
            return;
        };
        if self.has_loaded_once {
            self.scroll_to_anchor(&anchor, cx);
        } else {
            self.pending_anchor = Some(anchor);
        }
    }

    pub(super) fn scroll_to_anchor(&mut self, raw_anchor: &str, cx: &mut Context<Self>) -> bool {
        let Some(block_ix) = self.doc.find_anchor(raw_anchor) else {
            return false;
        };
        self.scroll_to_block(block_ix, cx);
        true
    }

    pub(super) fn scroll_to_block(&mut self, block_index: usize, cx: &mut Context<Self>) {
        let len = self.doc.blocks.len();
        if len == 0 {
            return;
        }
        let target = block_index.min(len - 1);
        self.active_toc_block = Some(target);
        self.list_state.scroll_to(ListOffset {
            item_ix: target,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    pub(super) fn update_source(
        &mut self,
        new_text: String,
        debounce_ms: u64,
        cx: &mut Context<Self>,
    ) {
        if self.source_text == new_text {
            return;
        }
        self.source_text = new_text;
        self.schedule_parse(debounce_ms, cx);
    }

    pub(super) fn rehighlight(&mut self, cx: &mut Context<Self>) {
        self.schedule_parse(0, cx);
    }

    pub(super) fn remeasure(&mut self, cx: &mut Context<Self>) {
        self.list_state.remeasure();
        cx.notify();
    }

    fn schedule_parse(&mut self, debounce_ms: u64, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let expected_gen = self.generation;
        let light = githalo::theme::is_light();
        let executor = cx.background_executor().clone();
        self.parsing = true;

        self.parse_task = Some(cx.spawn(async move |entity, cx| {
            if debounce_ms > 0 {
                executor.timer(Duration::from_millis(debounce_ms)).await;
            }
            let payload = entity
                .read_with(cx, |this, _| {
                    (this.generation == expected_gen).then(|| this.source_text.clone())
                })
                .ok()
                .flatten();
            let Some(text) = payload else {
                return;
            };
            let parsed = executor
                .spawn(async move { markdown::parse_markdown(&text, light) })
                .await;
            let _ = entity.update(cx, |this, cx| {
                if this.generation != expected_gen {
                    return;
                }
                let prev_top = this.list_state.logical_scroll_top();
                let was_loaded = this.has_loaded_once;
                let new_len = parsed.blocks.len();
                this.doc = Arc::new(parsed);
                this.list_state.reset(new_len);
                this.copied_block = None;
                this.has_loaded_once = true;
                this.parsing = false;

                if let Some(anchor) = this.pending_anchor.take() {
                    if let Some(target_ix) = this.doc.find_anchor(&anchor) {
                        this.active_toc_block = Some(target_ix);
                        this.list_state.scroll_to(ListOffset {
                            item_ix: target_ix,
                            offset_in_item: px(0.),
                        });
                    }
                } else if was_loaded && new_len > 0 {
                    this.list_state.scroll_to(ListOffset {
                        item_ix: prev_top.item_ix.min(new_len - 1),
                        offset_in_item: prev_top.offset_in_item,
                    });
                    this.sync_active_toc_from_scroll(prev_top.item_ix.min(new_len - 1), cx);
                } else {
                    this.active_toc_block = this.doc.toc.first().map(|e| e.block_index);
                }
                cx.notify();
            });
        }));
    }

    fn sync_active_toc_from_scroll(&mut self, visible_start: usize, cx: &mut Context<Self>) {
        let next = self
            .doc
            .toc
            .iter()
            .rfind(|entry| entry.block_index <= visible_start + 1)
            .or_else(|| self.doc.toc.first())
            .map(|entry| entry.block_index);
        if self.active_toc_block != next {
            self.active_toc_block = next;
            cx.notify();
        }
    }

    fn set_hover_hint(&mut self, hint: Option<String>, cx: &mut Context<Self>) {
        if self.last_hover_hint != hint {
            self.last_hover_hint = hint.clone();
            cx.emit(MarkdownPreviewEvent::HoverLink { hint });
        }
    }

    fn copy_code_block(&mut self, block_idx: usize, raw_code: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(raw_code.to_owned()));
        self.copied_block = Some(block_idx);
        let executor = cx.background_executor().clone();
        self.copy_reset_task = Some(cx.spawn(async move |entity, cx| {
            executor.timer(Duration::from_millis(1_800)).await;
            let _ = entity.update(cx, |this, cx| {
                if this.copied_block == Some(block_idx) {
                    this.copied_block = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }
}

fn render_rich_text(
    id: impl Into<ElementId>,
    rich: &RichText,
    entity: gpui::WeakEntity<MarkdownPreview>,
    base_color: u32,
) -> AnyElement {
    let t = theme();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut font_overrides: Vec<(Range<usize>, SharedString)> = Vec::new();
    let mut clickable_ranges: Vec<Range<usize>> = Vec::new();
    let mut clickable_urls: Vec<String> = Vec::new();

    for span in &rich.spans {
        let range = span.start..span.end;
        let mut style = HighlightStyle::default();
        if span.style.bold {
            style.font_weight = Some(FontWeight::BOLD);
        }
        if span.style.italic {
            style.font_style = Some(FontStyle::Italic);
        }
        if span.style.strikethrough {
            style.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.),
                color: Some(rgb(t.subtle).into()),
            });
        }
        if span.style.code {
            style.background_color = Some(rgb(t.md_code_inline_bg).into());
            style.color = Some(rgb(t.md_code_inline_fg).into());
            font_overrides.push((range.clone(), mono_font()));
        }
        if let Some(link_idx) = span.style.link_idx
            && let Some(link) = rich.links.get(link_idx)
        {
            style.color = Some(rgb(t.link).into());
            style.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(rgb(t.link).into()),
                wavy: false,
            });
            clickable_ranges.push(range.clone());
            clickable_urls.push(link.url.clone());
        } else if !span.style.code && style.color.is_none() && span.style.strikethrough {
            style.color = Some(rgb(t.subtle).into());
        } else if !span.style.code && style.color.is_none() {
            let _ = base_color;
        }
        highlights.push((range, style));
    }

    // 合并相邻且指向同一链接的 range，避免链接内包含粗体/行内代码时按下与抬起落入不同区间导致点击无效。
    let mut merged_ranges: Vec<Range<usize>> = Vec::with_capacity(clickable_ranges.len());
    let mut merged_urls: Vec<String> = Vec::with_capacity(clickable_urls.len());
    for (range, url) in clickable_ranges.into_iter().zip(clickable_urls) {
        if let (Some(prev_r), Some(prev_u)) = (merged_ranges.last_mut(), merged_urls.last())
            && prev_r.end == range.start
            && prev_u == &url
        {
            prev_r.end = range.end;
        } else {
            merged_ranges.push(range);
            merged_urls.push(url);
        }
    }

    let mut styled = StyledText::new(SharedString::from(rich.text.clone()));
    if !highlights.is_empty() {
        styled = styled.with_highlights(highlights);
    }
    if !font_overrides.is_empty() {
        styled = styled.with_font_family_overrides(font_overrides);
    }

    if merged_ranges.is_empty() {
        return styled.into_any_element();
    }

    let hover_ranges = merged_ranges.clone();
    let hover_urls = merged_urls.clone();
    let click_entity = entity.clone();
    let hover_entity = entity;

    InteractiveText::new(id, styled)
        .on_click(merged_ranges, move |ix, _, cx| {
            if let Some(url) = merged_urls.get(ix).cloned() {
                let _ = click_entity.update(cx, |_, cx| {
                    cx.emit(MarkdownPreviewEvent::OpenLink { raw_url: url });
                });
            }
        })
        .on_hover(move |char_ix, _, _, cx| {
            let hint = char_ix.and_then(|pos| {
                hover_ranges
                    .iter()
                    .position(|r| r.contains(&pos))
                    .and_then(|idx| hover_urls.get(idx))
                    .cloned()
            });
            let _ = hover_entity.update(cx, |this, cx| {
                this.set_hover_hint(hint, cx);
            });
        })
        .into_any_element()
}

fn cjk_display_width(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn compute_table_column_widths(
    headers: &[RichText],
    rows: &[Vec<RichText>],
    cols: usize,
) -> Vec<f32> {
    if cols == 0 {
        return Vec::new();
    }
    let mut widths = vec![88.0_f32; cols];
    for (c, cell) in headers.iter().enumerate().take(cols) {
        let chars = cjk_display_width(&cell.plain_text()).clamp(6, 30) as f32;
        widths[c] = widths[c].max(chars * 8.4 + 24.0);
    }
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(cols) {
            let chars = cjk_display_width(&cell.plain_text()).clamp(6, 32) as f32;
            widths[c] = widths[c].max(chars * 8.0 + 22.0);
        }
    }
    for w in &mut widths {
        *w = w.clamp(88.0, 280.0);
    }
    widths
}

fn callout_palette(kind: CalloutKind) -> (&'static str, &'static str, u32, u32, u32) {
    let t = theme();
    match kind {
        CalloutKind::Note => ("说明", "Note", t.link, t.accent_bg, t.accent_border),
        CalloutKind::Tip => ("提示", "Tip", t.success, t.success_bg, t.success_border),
        CalloutKind::Important => (
            "重要",
            "Important",
            t.remote_text,
            t.remote_bg,
            t.remote_border,
        ),
        CalloutKind::Warning => ("注意", "Warning", t.warning, t.warn_bg, t.warn_border),
        CalloutKind::Caution => ("警示", "Caution", t.error, t.danger_bg, t.danger_border),
    }
}

struct BlockRenderContext {
    path: PathBuf,
    worktree_root: Option<PathBuf>,
    copied_block: Option<usize>,
    weak: WeakEntity<MarkdownPreview>,
}

fn render_block(
    block_idx: usize,
    block: &MarkdownBlock,
    total_blocks: usize,
    rctx: &BlockRenderContext,
) -> AnyElement {
    let t = theme();
    let weak = rctx.weak.clone();
    let is_first = block_idx == 0;
    let is_last = block_idx + 1 == total_blocks;

    let inner: AnyElement = match block {
        MarkdownBlock::Heading { level, text, .. } => {
            let (font_rems, weight, top_gap, bottom_gap, with_rule) = match level {
                1 => (1.55, FontWeight::BOLD, 4.0, 12.0, true),
                2 => (1.28, FontWeight::SEMIBOLD, 14.0, 10.0, true),
                3 => (1.10, FontWeight::SEMIBOLD, 10.0, 6.0, false),
                4 => (0.98, FontWeight::SEMIBOLD, 8.0, 4.0, false),
                5 => (0.90, FontWeight::MEDIUM, 6.0, 4.0, false),
                _ => (0.84, FontWeight::MEDIUM, 4.0, 4.0, false),
            };
            let heading_color = if *level >= 6 { t.subtle } else { t.text };
            div()
                .w_full()
                .mt(px(if is_first { 0.0 } else { top_gap }))
                .mb(px(bottom_gap))
                .when(with_rule, |d| {
                    d.pb(px(6.)).border_b_1().border_color(rgb(t.md_hr))
                })
                .text_size(rems(font_rems))
                .font_weight(weight)
                .line_height(rems(font_rems * 1.32))
                .text_color(rgb(heading_color))
                .child(render_rich_text(
                    ("md-heading", block_idx),
                    text,
                    weak,
                    heading_color,
                ))
                .into_any_element()
        }

        MarkdownBlock::Paragraph { text } => div()
            .w_full()
            .mb(px(10.))
            .text_size(rems(0.92))
            .line_height(rems(1.65))
            .text_color(rgb(t.text))
            .child(render_rich_text(("md-para", block_idx), text, weak, t.text))
            .into_any_element(),

        MarkdownBlock::CodeBlock {
            language,
            raw_code,
            lines,
        } => render_code_block(
            block_idx,
            language,
            raw_code,
            lines,
            rctx.copied_block == Some(block_idx),
            weak,
        ),

        MarkdownBlock::BlockQuote {
            callout,
            paragraphs,
        } => {
            if let Some(kind) = callout {
                let (zh_title, en_title, accent, bg, border) = callout_palette(*kind);
                div()
                    .w_full()
                    .mb(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(border))
                    .border_l(px(3.5))
                    .bg(rgb(bg))
                    .px(px(14.))
                    .py(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(rems(0.80))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(accent))
                            .child(tr(zh_title, en_title)),
                    )
                    .children(paragraphs.iter().enumerate().map(|(pi, p)| {
                        div()
                            .text_size(rems(0.89))
                            .line_height(rems(1.58))
                            .text_color(rgb(t.text))
                            .child(render_rich_text(
                                ("md-callout-p", block_idx * 1000 + pi),
                                p,
                                weak.clone(),
                                t.text,
                            ))
                    }))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .mb(px(12.))
                    .rounded_r(px(6.))
                    .border_l(px(3.0))
                    .border_color(rgb(t.brand))
                    .bg(rgb(t.md_quote_bg))
                    .px(px(14.))
                    .py(px(9.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(paragraphs.iter().enumerate().map(|(pi, p)| {
                        div()
                            .text_size(rems(0.90))
                            .line_height(rems(1.60))
                            .text_color(rgb(t.muted))
                            .child(render_rich_text(
                                ("md-quote-p", block_idx * 1000 + pi),
                                p,
                                weak.clone(),
                                t.muted,
                            ))
                    }))
                    .into_any_element()
            }
        }

        MarkdownBlock::ListItem {
            depth,
            ordered_number,
            task,
            text,
            extra_paragraphs,
        } => {
            let indent = (*depth as f32) * 20.0;
            let marker: AnyElement = if let Some(checked) = task {
                div()
                    .w(px(14.))
                    .h(px(14.))
                    .mt(px(4.))
                    .flex_shrink_0()
                    .rounded(px(3.5))
                    .border_1()
                    .border_color(rgb(if *checked {
                        t.brand_border
                    } else {
                        t.check_unchecked_border
                    }))
                    .bg(rgb(if *checked { t.brand } else { t.panel }))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(t.primary_text))
                    .child(if *checked { "✓" } else { "" })
                    .into_any_element()
            } else if let Some(num) = ordered_number {
                div()
                    .min_w(px(22.))
                    .flex_shrink_0()
                    .text_align(TextAlign::Right)
                    .text_size(rems(0.88))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.subtle))
                    .child(format!("{num}."))
                    .into_any_element()
            } else {
                let bullet = match depth % 3 {
                    0 => "•",
                    1 => "◦",
                    _ => "▪",
                };
                div()
                    .w(px(16.))
                    .flex_shrink_0()
                    .text_align(TextAlign::Center)
                    .text_size(rems(0.92))
                    .text_color(rgb(t.brand))
                    .child(bullet)
                    .into_any_element()
            };

            let text_color = if *task == Some(true) {
                t.muted
            } else {
                t.text
            };

            div()
                .w_full()
                .pl(px(indent))
                .mb(px(5.))
                .flex()
                .items_start()
                .gap(px(8.))
                .child(marker)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .when(!text.is_empty(), |col| {
                            col.child(
                                div()
                                    .text_size(rems(0.92))
                                    .line_height(rems(1.62))
                                    .text_color(rgb(text_color))
                                    .child(render_rich_text(
                                        ("md-li", block_idx),
                                        text,
                                        weak.clone(),
                                        text_color,
                                    )),
                            )
                        })
                        .children(extra_paragraphs.iter().enumerate().map(|(pi, extra)| {
                            div()
                                .text_size(rems(0.90))
                                .line_height(rems(1.58))
                                .text_color(rgb(t.muted))
                                .child(render_rich_text(
                                    ("md-li-extra", block_idx * 1000 + pi),
                                    extra,
                                    weak.clone(),
                                    t.muted,
                                ))
                        })),
                )
                .into_any_element()
        }

        MarkdownBlock::Table {
            alignments,
            headers,
            rows,
            truncated_rows,
        } => render_table(block_idx, alignments, headers, rows, *truncated_rows, weak),

        MarkdownBlock::Image {
            alt,
            url,
            title,
            link_url,
        } => render_image_block(
            block_idx,
            alt,
            url,
            title,
            link_url.as_deref(),
            rctx,
        ),

        MarkdownBlock::ThematicBreak => div()
            .w_full()
            .my(px(14.))
            .h(px(1.))
            .bg(rgb(t.md_hr))
            .into_any_element(),

        MarkdownBlock::TruncatedNotice { original_bytes } => div()
            .w_full()
            .my(px(12.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(t.warn_border))
            .bg(rgb(t.warn_bg))
            .px(px(14.))
            .py(px(10.))
            .text_size(rems(0.84))
            .text_color(rgb(t.warning))
            .child(if is_zh() {
                format!(
                    "文档体积较大（{:.1} KiB），已截断超出 512 KiB 部分的预览以保障流畅度；请切换到「源码」查看完整内容。",
                    *original_bytes as f64 / 1024.0
                )
            } else {
                format!(
                    "Document is large ({:.1} KiB); preview is capped at 512 KiB for responsiveness. Switch to Source to view full contents.",
                    *original_bytes as f64 / 1024.0
                )
            })
            .into_any_element(),
    };

    div()
        .w_full()
        .flex()
        .justify_center()
        .when(is_first, |d| d.pt(px(22.)))
        .when(is_last, |d| d.pb(px(48.)))
        .child(
            div()
                .w_full()
                .max_w(px(820.))
                .px(px(28.))
                .min_w_0()
                .child(inner),
        )
        .into_any_element()
}

fn render_code_block(
    block_idx: usize,
    language: &str,
    raw_code: &str,
    lines: &[HighlightedCodeLine],
    copied: bool,
    weak: WeakEntity<MarkdownPreview>,
) -> AnyElement {
    let t = theme();
    let lang_badge = if language.trim().is_empty() {
        "TEXT".to_owned()
    } else {
        language.trim().to_ascii_uppercase()
    };
    let copy_payload = raw_code.to_owned();

    div()
        .w_full()
        .mb(px(14.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(t.border))
        .bg(rgb(t.md_code_block_bg))
        .overflow_hidden()
        .child(
            div()
                .h(px(30.))
                .px(px(12.))
                .flex()
                .items_center()
                .justify_between()
                .bg(rgb(t.md_code_header_bg))
                .border_b_1()
                .border_color(rgb(t.border))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_family(mono_font())
                        .text_color(rgb(t.subtle))
                        .child(lang_badge),
                )
                .child(
                    div()
                        .id(("md-copy-code", block_idx))
                        .h(px(21.))
                        .px(px(8.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(if copied { t.brand_border } else { t.border }))
                        .bg(rgb(if copied { t.brand_bg } else { t.panel }))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(11.))
                        .text_color(rgb(if copied { t.brand_text } else { t.muted }))
                        .hover(|s| {
                            if copied {
                                s
                            } else {
                                s.bg(rgb(t.hover)).text_color(rgb(t.text))
                            }
                        })
                        .child(if copied {
                            tr("✓ 已复制", "✓ Copied")
                        } else {
                            tr("复制", "Copy")
                        })
                        .on_click(move |_, _, cx| {
                            let payload = copy_payload.clone();
                            let _ = weak.update(cx, |this, cx| {
                                this.copy_code_block(block_idx, &payload, cx);
                            });
                        }),
                ),
        )
        .child(
            div()
                .id(("md-code-scroll", block_idx))
                .w_full()
                .overflow_x_scroll()
                .px(px(14.))
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .font_family(super::history::code_font())
                        .font_weight(super::history::code_font_weight())
                        .text_size(px(githalo::code_style::font_size_px()))
                        .line_height(px(githalo::code_style::row_height_px()))
                        .text_color(rgb(t.text))
                        .children(lines.iter().map(|line| {
                            if line.text.is_empty() {
                                div()
                                    .h(px(githalo::code_style::row_height_px()))
                                    .into_any_element()
                            } else if line.spans.is_empty() {
                                div()
                                    .whitespace_nowrap()
                                    .child(SharedString::from(line.text.clone()))
                                    .into_any_element()
                            } else {
                                let highlights = line.spans.iter().map(|s| {
                                    (
                                        s.start..s.end,
                                        HighlightStyle {
                                            color: Some(rgb(s.color).into()),
                                            font_weight: s.bold.then_some(FontWeight::BOLD),
                                            font_style: s.italic.then_some(FontStyle::Italic),
                                            ..Default::default()
                                        },
                                    )
                                });
                                div()
                                    .whitespace_nowrap()
                                    .child(
                                        StyledText::new(SharedString::from(line.text.clone()))
                                            .with_highlights(highlights),
                                    )
                                    .into_any_element()
                            }
                        })),
                ),
        )
        .into_any_element()
}

fn align_cell_style(div: Div, align: TableAlign) -> Div {
    match align {
        TableAlign::Left => div.justify_start().text_align(TextAlign::Left),
        TableAlign::Center => div.justify_center().text_align(TextAlign::Center),
        TableAlign::Right => div.justify_end().text_align(TextAlign::Right),
    }
}

fn render_table(
    block_idx: usize,
    alignments: &[TableAlign],
    headers: &[RichText],
    rows: &[Vec<RichText>],
    truncated_rows: usize,
    weak: gpui::WeakEntity<MarkdownPreview>,
) -> AnyElement {
    let t = theme();
    let cols = alignments
        .len()
        .max(headers.len())
        .max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return div().into_any_element();
    }
    let col_widths = compute_table_column_widths(headers, rows, cols);
    let total_width: f32 = col_widths.iter().sum();

    div()
        .w_full()
        .mb(px(14.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(t.border))
        .bg(rgb(t.panel))
        .overflow_hidden()
        .child(
            div()
                .id(("md-table-scroll", block_idx))
                .w_full()
                .overflow_x_scroll()
                .child(
                    div()
                        .w_full()
                        .min_w(px(total_width))
                        .flex()
                        .flex_col()
                        .when(!headers.is_empty(), |tbl| {
                            tbl.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .bg(rgb(t.md_table_header_bg))
                                    .border_b_1()
                                    .border_color(rgb(t.border_strong))
                                    .children((0..cols).map(|col_ix| {
                                        let align = alignments
                                            .get(col_ix)
                                            .copied()
                                            .unwrap_or(TableAlign::Left);
                                        let cell = headers.get(col_ix);
                                        let base = div()
                                            .flex_grow(1.0)
                                            .flex_shrink_0()
                                            .w(px(col_widths[col_ix]))
                                            .px(px(12.))
                                            .py(px(8.))
                                            .when(col_ix > 0, |c| {
                                                c.border_l_1().border_color(rgb(t.border))
                                            })
                                            .flex()
                                            .items_center()
                                            .text_size(rems(0.84))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text));
                                        align_cell_style(base, align).when_some(cell, |c, rt| {
                                            c.child(render_rich_text(
                                                (
                                                    "md-th",
                                                    block_idx * 1000 + col_ix,
                                                ),
                                                rt,
                                                weak.clone(),
                                                t.text,
                                            ))
                                        })
                                    })),
                            )
                        })
                        .children(rows.iter().enumerate().map(|(row_ix, row)| {
                            let row_bg = if row_ix % 2 == 1 {
                                t.md_table_stripe_bg
                            } else {
                                t.panel
                            };
                            div()
                                .w_full()
                                .flex()
                                .bg(rgb(row_bg))
                                .when(row_ix > 0 || !headers.is_empty(), |r| {
                                    r.border_t_1().border_color(rgb(t.border))
                                })
                                .children((0..cols).map(|col_ix| {
                                    let align = alignments
                                        .get(col_ix)
                                        .copied()
                                        .unwrap_or(TableAlign::Left);
                                    let cell = row.get(col_ix);
                                    let base = div()
                                        .flex_grow(1.0)
                                        .flex_shrink_0()
                                        .w(px(col_widths[col_ix]))
                                        .px(px(12.))
                                        .py(px(7.))
                                        .when(col_ix > 0, |c| {
                                            c.border_l_1().border_color(rgb(t.border))
                                        })
                                        .flex()
                                        .items_center()
                                        .text_size(rems(0.85))
                                        .line_height(rems(1.48))
                                        .text_color(rgb(t.text));
                                    align_cell_style(base, align).when_some(cell, |c, rt| {
                                        c.child(render_rich_text(
                                            (
                                                "md-td",
                                                block_idx * 100_000 + row_ix * 64 + col_ix,
                                            ),
                                            rt,
                                            weak.clone(),
                                            t.text,
                                        ))
                                    })
                                }))
                        }))
                        .when(truncated_rows > 0, |tbl| {
                            tbl.child(
                                div()
                                    .px(px(12.))
                                    .py(px(6.))
                                    .border_t_1()
                                    .border_color(rgb(t.border))
                                    .bg(rgb(t.md_table_header_bg))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.subtle))
                                    .child(if is_zh() {
                                        format!("已省略其余 {truncated_rows} 行表格数据（切换「源码」可查看全文）")
                                    } else {
                                        format!("{truncated_rows} more rows omitted (switch to Source to inspect)")
                                    }),
                            )
                        }),
                ),
        )
        .into_any_element()
}

fn render_image_block(
    block_idx: usize,
    alt: &str,
    url: &str,
    title: &str,
    link_url: Option<&str>,
    rctx: &BlockRenderContext,
) -> AnyElement {
    let t = theme();
    let weak = rctx.weak.clone();
    let local_path = rctx
        .worktree_root
        .as_deref()
        .and_then(|root| markdown::resolve_local_image_path(root, &rctx.path, url));

    if let Some(abs_path) = local_path {
        let alt_text = alt.to_owned();
        let caption = if !alt.is_empty() {
            alt.to_owned()
        } else {
            title.to_owned()
        };
        let click_url = link_url.map(ToOwned::to_owned);
        return div()
            .w_full()
            .my(px(10.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.card))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id(("md-local-img-wrap", block_idx))
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(
                        img(abs_path)
                            .max_w_full()
                            .max_h(px(460.))
                            .object_fit(ObjectFit::Contain)
                            .rounded(px(6.))
                            .with_fallback(move || {
                                div()
                                    .px(px(12.))
                                    .py(px(8.))
                                    .rounded(px(6.))
                                    .bg(rgb(theme().panel))
                                    .text_size(px(12.))
                                    .text_color(rgb(theme().subtle))
                                    .child(if alt_text.is_empty() {
                                        tr("无法加载本地图片", "Unable to load local image")
                                            .to_owned()
                                    } else {
                                        if is_zh() {
                                            format!("[图片: {alt_text}]")
                                        } else {
                                            format!("[Image: {alt_text}]")
                                        }
                                    })
                                    .into_any_element()
                            }),
                    )
                    .when_some(click_url, |wrap, target_url| {
                        let hover_hint = target_url.clone();
                        let click_weak = weak.clone();
                        let hover_weak = weak.clone();
                        wrap.on_click(move |_, _, cx| {
                            let url = target_url.clone();
                            let _ = click_weak.update(cx, |_, cx| {
                                cx.emit(MarkdownPreviewEvent::OpenLink { raw_url: url });
                            });
                        })
                        .on_hover(move |hovered, _, cx| {
                            let hint = (*hovered).then(|| hover_hint.clone());
                            let _ = hover_weak.update(cx, |this, cx| {
                                this.set_hover_hint(hint, cx);
                            });
                        })
                    }),
            )
            .when(!caption.is_empty(), |box_el| {
                box_el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(t.subtle))
                        .child(caption),
                )
            })
            .into_any_element();
    }

    // 远端图片或无法本地访问的图片：避免发起网络请求，渲染清爽的图文链接卡片。
    let open_target = link_url.unwrap_or(url).to_owned();
    let hover_target = open_target.clone();
    let click_weak = weak.clone();
    let hover_weak = weak;
    let label = if !alt.is_empty() {
        alt.to_owned()
    } else if !title.is_empty() {
        title.to_owned()
    } else {
        url.to_owned()
    };

    div()
        .id(("md-remote-img-card", block_idx))
        .w_full()
        .my(px(8.))
        .px(px(12.))
        .py(px(9.))
        .rounded(px(7.))
        .border_1()
        .border_color(rgb(t.border))
        .bg(rgb(t.card))
        .hover(|s| s.bg(rgb(t.hover)).border_color(rgb(t.border_strong)))
        .flex()
        .items_center()
        .gap(px(10.))
        .child(pill("IMG", t.accent_bg, t.accent_border, t.link))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    elide(label)
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(t.text)),
                )
                .child(
                    elide(url.to_owned())
                        .text_size(px(11.))
                        .text_color(rgb(t.subtle)),
                ),
        )
        .on_click(move |_, _, cx| {
            let url = open_target.clone();
            let _ = click_weak.update(cx, |_, cx| {
                cx.emit(MarkdownPreviewEvent::OpenLink { raw_url: url });
            });
        })
        .on_hover(move |hovered, _, cx| {
            let hint = (*hovered).then(|| hover_target.clone());
            let _ = hover_weak.update(cx, |this, cx| {
                this.set_hover_hint(hint, cx);
            });
        })
        .into_any_element()
}

fn render_toc_panel(
    entries: &[TocEntry],
    active_block: Option<usize>,
    scroll: &ScrollHandle,
    cx: &mut Context<MarkdownPreview>,
) -> Div {
    let t = theme();
    let min_level = entries.iter().map(|e| e.level).min().unwrap_or(1);

    div()
        .w(px(210.))
        .flex_shrink_0()
        .h_full()
        .bg(rgb(t.sidebar_bg))
        .border_l_1()
        .border_color(rgb(t.border))
        .flex()
        .flex_col()
        .min_h_0()
        .child(
            div()
                .h(px(32.))
                .px(px(10.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(rgb(t.border))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(Icon::ListTree, t.muted))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.muted))
                                .child(if is_zh() {
                                    format!("目录 ({})", entries.len())
                                } else {
                                    format!("Outline ({})", entries.len())
                                }),
                        ),
                )
                .child(
                    icon_button(
                        "md-toc-close",
                        Icon::Close,
                        tr("收起目录大纲", "Hide Outline"),
                    )
                    .size(px(20.))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(MarkdownPreviewEvent::ToggleToc);
                    })),
                ),
        )
        .child(
            div()
                .id("md-toc-scroll")
                .flex_1()
                .min_h_0()
                .track_scroll(scroll)
                .overflow_y_scroll()
                .p(px(6.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(entries.iter().enumerate().map(|(ix, entry)| {
                    let is_active = active_block == Some(entry.block_index);
                    let indent = (entry.level.saturating_sub(min_level) as f32) * 11.0;
                    let target_block = entry.block_index;
                    let title = if entry.title.is_empty() {
                        entry.anchor.clone()
                    } else {
                        entry.title.clone()
                    };
                    div()
                        .id(("md-toc-item", ix))
                        .relative()
                        .h(px(25.))
                        .pl(px(10.0 + indent))
                        .pr(px(8.))
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .when(is_active, |row| {
                            row.bg(rgb(t.active))
                                .text_color(rgb(t.brand_text))
                                .font_weight(FontWeight::MEDIUM)
                        })
                        .when(!is_active, |row| {
                            row.text_color(rgb(if entry.level <= 2 { t.text } else { t.muted }))
                                .hover(|s| s.bg(rgb(t.hover)).text_color(rgb(t.text)))
                        })
                        .when(is_active, |row| row.child(selection_bar()))
                        .child(elide(title).text_size(px(11.8)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.scroll_to_block(target_block, cx);
                        }))
                })),
        )
}

fn render_list_scrollbar(list_state: ListState) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let max_offset = list_state.max_offset_for_scrollbar();
            if max_offset.y <= px(1.) || bounds.size.height <= px(8.) {
                return;
            }
            let viewport_h = list_state.viewport_bounds().size.height.max(px(1.));
            let total_h = viewport_h + max_offset.y;
            let track_h = bounds.size.height;
            let thumb_h = ((viewport_h / total_h) * track_h).clamp(px(24.), track_h);
            let cur_y = list_state
                .scroll_px_offset_for_scrollbar()
                .y
                .clamp(px(0.), max_offset.y);
            let ratio = cur_y / max_offset.y;
            let top = bounds.origin.y + (track_h - thumb_h) * ratio;
            let rect = Bounds::new(point(bounds.origin.x + px(2.), top), size(px(5.), thumb_h));
            window.paint_quad(fill(rect, rgba(theme().scrollbar_thumb_rgba)));
        },
    )
    .absolute()
    .top(px(4.))
    .bottom(px(4.))
    .right(px(2.))
    .w(px(9.))
    .into_any_element()
}

impl Render for MarkdownPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme();
        let doc = self.doc.clone();
        let block_count = doc.blocks.len();
        let entity = cx.entity().downgrade();
        let show_toc = self.toc_visible && !doc.toc.is_empty();

        let body: AnyElement = if !self.has_loaded_once && self.parsing {
            empty(tr("正在解析 Markdown 文档…", "Rendering Markdown preview…")).into_any_element()
        } else if block_count == 0 {
            empty(tr("空白 Markdown 文档", "Empty Markdown document")).into_any_element()
        } else {
            let list_state = self.list_state.clone();
            let list_doc = doc.clone();
            let rctx = BlockRenderContext {
                path: self.path.clone(),
                worktree_root: self.worktree_root.clone(),
                copied_block: self.copied_block,
                weak: entity,
            };
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(
                    list(list_state.clone(), move |ix, _, _| {
                        let Some(block) = list_doc.blocks.get(ix) else {
                            return div().into_any_element();
                        };
                        render_block(ix, block, list_doc.blocks.len(), &rctx)
                    })
                    .size_full(),
                )
                .child(render_list_scrollbar(list_state))
                .into_any_element()
        };

        div()
            .id("markdown-preview-root")
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(rgb(t.md_surface))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.set_hover_hint(None, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(body),
            )
            .when(show_toc, |root| {
                root.child(render_toc_panel(
                    &doc.toc,
                    self.active_toc_block,
                    &self.toc_scroll,
                    cx,
                ))
            })
    }
}
