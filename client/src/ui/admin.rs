use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use githalo::branch_ops::PullStrategy;
use githalo::git_env::{
    GitBinarySettings, GitProbeResult, effective_override_for, probe_git_executable,
    resolve_git_executable,
};
use githalo::history::ChangedFile;
use githalo::i18n::{
    AUTO_FETCH_INTERVALS, AutoFetchInterval, AutoFetchScope, CommitDetailsPosition,
    LanguagePreference, is_zh, tr,
};
use githalo::syntax::{self, SyntaxSpan};
use githalo::theme::{self as app_theme, ThemePreference};
use githalo::workspace::{Action, FileInspectData, GroupId, RepoOpAction, WorktreeId};
use githalo::worktree::WorktreeTarget;
use gpui::{
    AnyElement, ClipboardItem, Context, Div, Entity, Focusable, FontStyle, FontWeight,
    HighlightStyle, MouseButton, PathPromptOptions, Pixels, Role, ScrollStrategy, SharedString,
    StyledText, Toggled, UniformListScrollHandle, Window, div, prelude::*, px, rgb, uniform_list,
};

use super::components::*;
use super::file_icons::file_type_icon;
use super::history::mono_font;
use super::operations::review_detail;
use super::overlay::{Dialog, Overlay, dialog_heading};
use super::{Confirm, DesktopView, TextField, text_field};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SettingsSection {
    #[default]
    Appearance,
    General,
    Updates,
    Workspace,
    Shortcuts,
}

pub(super) struct CloneRepoForm {
    pub(super) group: Option<GroupId>,
    pub(super) url_input: Entity<TextField>,
    pub(super) dest_input: Entity<TextField>,
    pub(super) branch_input: Entity<TextField>,
    pub(super) error: Option<SharedString>,
}

pub(super) struct InitRepoForm {
    pub(super) group: Option<GroupId>,
    pub(super) dir_input: Entity<TextField>,
    pub(super) branch_input: Entity<TextField>,
    pub(super) error: Option<SharedString>,
}

pub(super) struct RemotesDialog {
    pending_remove: Option<githalo::repo_admin::RemoteEntry>,
    pub(super) target: WorktreeTarget,
    pub(super) name_input: Entity<TextField>,
    pub(super) url_input: Entity<TextField>,
    pub(super) error: Option<SharedString>,
}

/// 全局默认或按项目独立配置 Git 可执行文件/安装目录的对话框状态。
pub(super) struct GitPathConfigDialog {
    pub(super) repo: Option<(Option<WorktreeId>, String, PathBuf)>,
    pub(super) return_to_settings: bool,
    pub(super) path_input: Entity<TextField>,
    pub(super) probe_seq: u64,
    pub(super) probing: bool,
    pub(super) probe_result: Option<Result<GitProbeResult, String>>,
    pub(super) error: Option<SharedString>,
}

/// Which font setting the font picker edits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FontTarget {
    Interface,
    Code,
}

/// Font picker opened from the settings Appearance pane.
pub(super) struct FontPickerDialog {
    pub(super) target: FontTarget,
    pub(super) filter: Entity<TextField>,
    pub(super) fonts: Arc<Vec<SharedString>>,
}

pub(super) struct PrecomputedBlameRow {
    oid: String,
    short_oid: SharedString,
    author: SharedString,
    date: SharedString,
    line_no: usize,
    line_no_str: SharedString,
    display_content: SharedString,
    same_as_prev: bool,
    age_bucket: usize,
}

pub(super) struct BlameCommitSummary {
    short_oid: SharedString,
    author: SharedString,
    date: SharedString,
    summary: SharedString,
    line_count: usize,
}

#[derive(Default)]
struct FileInspectFilterCache {
    query: String,
    blame_indices: Rc<Vec<usize>>,
    history_indices: Rc<Vec<usize>>,
    jumped_line: Option<usize>,
}

pub(super) struct FileInspectViewCache {
    data_ptr: usize,
    light: bool,
    rows: Vec<PrecomputedBlameRow>,
    commits: HashMap<String, BlameCommitSummary>,
    syntax: Rc<OnceCell<Vec<Vec<SyntaxSpan>>>>,
    filter_cache: RefCell<FileInspectFilterCache>,
}

const MAX_BLAME_DISPLAY_BYTES: usize = 4_096;

fn format_blame_display_line(raw: &str) -> String {
    let mut end = raw.len().min(MAX_BLAME_DISPLAY_BYTES);
    let truncated = raw.len() > MAX_BLAME_DISPLAY_BYTES;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &raw[..end];
    let mut expanded = if slice.contains('\t') {
        slice.replace('\t', "    ")
    } else {
        slice.to_owned()
    };
    if expanded.len() > MAX_BLAME_DISPLAY_BYTES {
        let mut cap = MAX_BLAME_DISPLAY_BYTES;
        while cap > 0 && !expanded.is_char_boundary(cap) {
            cap -= 1;
        }
        expanded.truncate(cap);
        expanded.push_str(" …");
        return expanded;
    }
    if truncated {
        expanded.push_str(" …");
    }
    expanded
}

fn blame_author_initials(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let mut s = String::new();
        if let Some(c) = parts[0].chars().next() {
            s.extend(c.to_uppercase());
        }
        if let Some(c) = parts[parts.len() - 1].chars().next() {
            s.extend(c.to_uppercase());
        }
        s
    } else {
        name.chars()
            .take(2)
            .flat_map(|c| c.to_uppercase())
            .collect()
    }
}

fn blame_avatar_color(name: &str) -> u32 {
    let palette = theme().avatar_palette;
    let hash = name.bytes().fold(5381usize, |acc, b| {
        acc.wrapping_mul(33).wrapping_add(b as usize)
    });
    palette[hash % palette.len()]
}

type InspectFilterResult = (
    Option<usize>,
    Option<Rc<Vec<usize>>>,
    Option<Rc<Vec<usize>>>,
);

impl FileInspectViewCache {
    fn build(data: &Arc<FileInspectData>, light: bool) -> (Self, Vec<String>) {
        // Compute age buckets (0 = newest -> 5 = oldest) from sorted distinct dates.
        let distinct_dates: BTreeSet<&str> = data
            .blame
            .iter()
            .map(|l| l.date.as_str())
            .filter(|d| !d.is_empty())
            .collect();
        let date_rank: HashMap<&str, usize> = distinct_dates
            .iter()
            .rev()
            .enumerate()
            .map(|(idx, &date)| {
                let bucket = if distinct_dates.len() <= 1 {
                    0
                } else {
                    (idx * 5) / (distinct_dates.len() - 1)
                };
                (date, bucket.min(5))
            })
            .collect();

        // Seed commit subjects from `file_history_at` as fallback alongside porcelain summaries.
        let history_subjects: HashMap<&str, &str> = data
            .commits
            .iter()
            .map(|c| (c.oid.as_str(), c.subject.as_str()))
            .collect();

        let mut rows = Vec::with_capacity(data.blame.len());
        let mut highlight_lines = Vec::with_capacity(data.blame.len());
        let mut commits: HashMap<String, BlameCommitSummary> = HashMap::new();
        let mut prev_oid: Option<&str> = None;

        for line in &data.blame {
            let short = line.oid.get(..8).unwrap_or(&line.oid);
            let same_as_prev = prev_oid == Some(line.oid.as_str());
            prev_oid = Some(line.oid.as_str());
            let age_bucket = date_rank.get(line.date.as_str()).copied().unwrap_or(5);
            let display = format_blame_display_line(&line.content);
            highlight_lines.push(display.clone());

            commits
                .entry(line.oid.clone())
                .and_modify(|c| c.line_count += 1)
                .or_insert_with(|| {
                    let summary_text = if !line.summary.is_empty() {
                        line.summary.as_str()
                    } else {
                        history_subjects
                            .get(line.oid.as_str())
                            .copied()
                            .unwrap_or("")
                    };
                    BlameCommitSummary {
                        short_oid: SharedString::from(short.to_owned()),
                        author: SharedString::from(line.author.clone()),
                        date: SharedString::from(line.date.clone()),
                        summary: SharedString::from(summary_text.to_owned()),
                        line_count: 1,
                    }
                });

            rows.push(PrecomputedBlameRow {
                oid: line.oid.clone(),
                short_oid: SharedString::from(short.to_owned()),
                author: SharedString::from(line.author.clone()),
                date: SharedString::from(line.date.clone()),
                line_no: line.line_number,
                line_no_str: SharedString::from(line.line_number.to_string()),
                display_content: SharedString::from(display),
                same_as_prev,
                age_bucket,
            });
        }

        (
            Self {
                data_ptr: Arc::as_ptr(data) as usize,
                light,
                rows,
                commits,
                syntax: Rc::new(OnceCell::new()),
                filter_cache: RefCell::new(FileInspectFilterCache::default()),
            },
            highlight_lines,
        )
    }

    fn ensure_filter(
        &self,
        raw_query: &str,
        data: &FileInspectData,
        blame_scroll: &UniformListScrollHandle,
    ) -> InspectFilterResult {
        let trimmed = raw_query.trim();
        if trimmed.is_empty() {
            return (None, None, None);
        }
        // `:123` jumps directly to line 123 without filtering out surrounding context.
        if let Some(num_str) = trimmed.strip_prefix(':')
            && let Ok(target_line) = num_str.trim().parse::<usize>()
        {
            let target_idx = self
                .rows
                .binary_search_by_key(&target_line, |r| r.line_no)
                .unwrap_or_else(|i| i.min(self.rows.len().saturating_sub(1)));
            let mut fc = self.filter_cache.borrow_mut();
            if fc.query != trimmed || fc.jumped_line != Some(target_idx) {
                fc.query = trimmed.to_owned();
                fc.blame_indices = Rc::new(Vec::new());
                fc.history_indices = Rc::new(Vec::new());
                fc.jumped_line = Some(target_idx);
                if !self.rows.is_empty() {
                    blame_scroll.scroll_to_item(target_idx, ScrollStrategy::Center);
                }
            }
            return (Some(target_idx), None, None);
        }

        let mut fc = self.filter_cache.borrow_mut();
        if fc.query != trimmed {
            let needle = trimmed.to_lowercase();
            let blame_indices: Vec<usize> = self
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| {
                    r.display_content.to_lowercase().contains(&needle)
                        || r.author.to_lowercase().contains(&needle)
                        || r.short_oid.to_lowercase().contains(&needle)
                        || r.date.as_ref().contains(&needle)
                })
                .map(|(i, _)| i)
                .collect();
            let history_indices: Vec<usize> = data
                .commits
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    c.subject.to_lowercase().contains(&needle)
                        || c.author.to_lowercase().contains(&needle)
                        || c.oid.to_lowercase().contains(&needle)
                        || c.date.contains(&needle)
                })
                .map(|(i, _)| i)
                .collect();
            fc.query = trimmed.to_owned();
            fc.blame_indices = Rc::new(blame_indices);
            fc.history_indices = Rc::new(history_indices);
            fc.jumped_line = None;
        }
        (
            None,
            Some(Rc::clone(&fc.blame_indices)),
            Some(Rc::clone(&fc.history_indices)),
        )
    }
}

pub(super) struct FileInspectDialog {
    pub(super) target: WorktreeTarget,
    pub(super) revision: String,
    pub(super) path: PathBuf,
    pub(super) show_blame: bool,
    pub(super) filter_input: Entity<TextField>,
    pub(super) selected_oid: Option<String>,
    pub(super) blame_scroll: UniformListScrollHandle,
    pub(super) history_scroll: UniformListScrollHandle,
    pub(super) cache: Rc<RefCell<Option<Rc<FileInspectViewCache>>>>,
}

#[derive(Clone, Copy)]
enum CompareDiffLineKind {
    Hunk,
    Add,
    Del,
    Meta,
    Context,
}

struct CompareDiffLine {
    kind: CompareDiffLineKind,
    text: SharedString,
}

#[derive(Default)]
struct CompareDiffLinesCache {
    diff_ptr: usize,
    diff_len: usize,
    lines: Rc<Vec<CompareDiffLine>>,
}

pub(super) struct CompareRevisionsDialog {
    pub(super) target: WorktreeTarget,
    pub(super) from_oid: String,
    pub(super) to_oid: String,
    pub(super) from_label: Option<String>,
    pub(super) to_label: Option<String>,
    pub(super) to_working_tree: bool,
    pub(super) files_scroll: UniformListScrollHandle,
    pub(super) diff_scroll: UniformListScrollHandle,
    diff_cache: RefCell<CompareDiffLinesCache>,
}

pub(super) struct TagsDialog {
    pub(super) target: WorktreeTarget,
    pub(super) highlight_tag: Option<String>,
    pub(super) selected_remote: Option<String>,
    pub(super) scroll: UniformListScrollHandle,
}

impl DesktopView {
    pub(super) fn open_clone_dialog(
        &mut self,
        group: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let url_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "仓库地址（HTTPS / SSH / 本地路径）",
                    "Repository URL (HTTPS / SSH / local path)",
                ),
                String::new(),
                false,
                cx,
            )
        });
        let dest_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "目标空目录路径（绝对路径）",
                    "Empty destination directory (absolute path)",
                ),
                String::new(),
                false,
                cx,
            )
        });
        let branch_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "可选：指定检出分支（留空使用默认分支）",
                    "Optional: branch to checkout (default if empty)",
                ),
                String::new(),
                false,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::CloneRepo(CloneRepoForm {
                group,
                url_input: url_input.clone(),
                dest_input,
                branch_input,
                error: None,
            }),
            window,
            cx,
        );
        url_input.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn open_init_dialog(
        &mut self,
        group: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "新仓库目录路径（绝对路径）",
                    "New repository directory (absolute path)",
                ),
                String::new(),
                false,
                cx,
            )
        });
        let branch_input = cx.new(|cx| {
            TextField::new(
                tr("初始分支名", "Initial branch"),
                "main".to_owned(),
                false,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::InitRepo(InitRepoForm {
                group,
                dir_input: dir_input.clone(),
                branch_input,
                error: None,
            }),
            window,
            cx,
        );
        dir_input.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn open_remotes_dialog(
        &mut self,
        target: WorktreeTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "远端名称（如 origin / upstream）",
                    "Remote name (e.g. origin / upstream)",
                ),
                String::new(),
                false,
                cx,
            )
        });
        let url_input = cx.new(|cx| {
            TextField::new(
                tr("远端地址（URL 或本地路径）", "Remote URL or local path"),
                String::new(),
                false,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::Remotes(RemotesDialog {
                pending_remove: None,
                target: target.clone(),
                name_input,
                url_input,
                error: None,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::LoadRemotes { target }, cx);
    }

    pub(super) fn clone_repo_dialog(&self, form: &CloneRepoForm, cx: &mut Context<Self>) -> Div {
        let enabled = !self.workspace.repo_ops.admin_busy;
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(|view, _: &Confirm, window, cx| view.submit_clone(window, cx)))
            .child(dialog_heading(tr(
                "克隆远程仓库（Clone）",
                "Clone Repository",
            )))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("远端地址", "Remote URL")),
            )
            .child(form.url_input.clone())
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("本地目标目录", "Destination directory")),
            )
            .child(form.dest_input.clone())
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("分支名称", "Branch name")),
            )
            .child(form.branch_input.clone())
            .children(
                form.error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(self.review_buttons(
                "confirm-clone-repo",
                tr("开始克隆", "Clone"),
                enabled,
                Self::submit_clone,
                cx,
            ))
    }

    fn submit_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.repo_ops.admin_busy {
            return;
        }
        let Some(Overlay::Dialog(Dialog::CloneRepo(form))) = &mut self.overlay else {
            return;
        };
        if form.url_input.read(cx).is_composing()
            || form.dest_input.read(cx).is_composing()
            || form.branch_input.read(cx).is_composing()
        {
            return;
        }
        let url = form.url_input.read(cx).text().trim().to_owned();
        let dest = form.dest_input.read(cx).text().trim().to_owned();
        let branch = form.branch_input.read(cx).text().trim().to_owned();
        if url.is_empty() {
            form.error = Some(tr("请输入仓库地址", "Enter a repository URL").into());
            cx.notify();
            return;
        }
        if dest.is_empty() {
            form.error = Some(tr("请输入目标目录路径", "Enter a destination directory").into());
            cx.notify();
            return;
        }
        let action = RepoOpAction::CloneRepository {
            url,
            destination: PathBuf::from(dest),
            branch: (!branch.is_empty()).then_some(branch),
            group: form.group,
        };
        self.close_overlay(window, cx);
        self.dispatch_repo_op(action, cx);
    }

    pub(super) fn init_repo_dialog(&self, form: &InitRepoForm, cx: &mut Context<Self>) -> Div {
        let enabled = !self.workspace.repo_ops.admin_busy;
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(|view, _: &Confirm, window, cx| view.submit_init(window, cx)))
            .child(dialog_heading(tr(
                "初始化新 Git 仓库（Init）",
                "Initialize New Git Repository",
            )))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("仓库目录", "Repository directory")),
            )
            .child(form.dir_input.clone())
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("分支名称", "Branch name")),
            )
            .child(form.branch_input.clone())
            .children(
                form.error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(self.review_buttons(
                "confirm-init-repo",
                tr("初始化并添加", "Initialize & Add"),
                enabled,
                Self::submit_init,
                cx,
            ))
    }

    fn submit_init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.repo_ops.admin_busy {
            return;
        }
        let Some(Overlay::Dialog(Dialog::InitRepo(form))) = &mut self.overlay else {
            return;
        };
        if form.dir_input.read(cx).is_composing() || form.branch_input.read(cx).is_composing() {
            return;
        }
        let dir = form.dir_input.read(cx).text().trim().to_owned();
        let branch = form.branch_input.read(cx).text().trim().to_owned();
        if dir.is_empty() {
            form.error = Some(tr("请输入目标目录路径", "Enter a directory path").into());
            cx.notify();
            return;
        }
        let action = RepoOpAction::InitRepository {
            directory: PathBuf::from(dir),
            initial_branch: (!branch.is_empty()).then_some(branch),
            group: form.group,
        };
        self.close_overlay(window, cx);
        self.dispatch_repo_op(action, cx);
    }

    pub(super) fn cancel_admin_removal(&mut self, cx: &mut Context<Self>) -> bool {
        let dismissed = match &mut self.overlay {
            Some(Overlay::Dialog(Dialog::Remotes(form))) => form.pending_remove.take().is_some(),
            _ => false,
        };
        if dismissed {
            cx.notify();
        }
        dismissed
    }

    pub(super) fn remotes_dialog(
        &self,
        form: &RemotesDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let writable = self.daily_can_write() && self.active_worktree() == Some(&form.target);
        let remotes = state
            .remotes
            .as_ref()
            .filter(|(t, _)| t == &form.target)
            .map(|(_, list)| list.as_slice());

        if let Some(remote) = &form.pending_remove {
            let expected = remote.clone();
            let enabled = writable && remotes.is_some_and(|list| list.contains(remote));
            let target = form.target.clone();
            return div().flex().flex_col().gap(px(12.))
                .child(dialog_heading(tr("移除远端仓库？", "Remove remote?")))
                .child(review_detail(tr("远端名称","Remote"),remote.name.clone()))
                .child(review_detail(tr("地址","URL"),remote.fetch_url.clone()))
                .child(div().text_color(rgb(theme().muted)).child(tr("此操作会移除本地远端配置及其跟踪引用。服务器上的仓库会保留。","This removes the local remote and its tracking refs. The repository on the server is kept.")))
                .child(div().flex().justify_end().gap(px(8.))
                    .child(text_button("cancel-remove-remote",tr("取消","Cancel"),false).on_click(cx.listener(|v,_,_,cx|{v.cancel_admin_removal(cx);})))
                    .child(danger_button("confirm-remove-remote",tr("移除远端","Remove remote"),enabled).when(enabled,|b|b.on_click(cx.listener(move|v,_,_,cx|{
                        if !v.cancel_admin_removal(cx){return}
                        v.dispatch_repo_op(RepoOpAction::RemoveRemote{target:target.clone(),name:expected.name.clone()},cx);
                    })))));
        }
        let list_view = match remotes {
            Some(list) if !list.is_empty() => div()
                .id("remotes-list")
                .max_h((viewport_height * 0.30).clamp(px(90.), px(220.)))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(5.))
                .children(list.iter().enumerate().map(|(idx, r)| {
                    let remove_remote = r.clone();
                    div()
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(rgb(theme().panel))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(pill(
                                            r.name.clone(),
                                            theme().accent_bg,
                                            theme().accent_border,
                                            theme().link,
                                        ))
                                        .child(elide(r.fetch_url.clone()).flex_1()),
                                )
                                .when(r.push_url != r.fetch_url, |box_div| {
                                    box_div.child(
                                        elide(format!("Push: {}", r.push_url))
                                            .text_size(px(11.))
                                            .text_color(rgb(theme().subtle)),
                                    )
                                }),
                        )
                        .child(
                            danger_button(("remove-remote", idx), tr("删除", "Remove"), writable)
                                .h(px(23.))
                                .text_size(px(11.5))
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(move |view, _, window, cx| {
                                        if let Some(Overlay::Dialog(Dialog::Remotes(form))) =
                                            &mut view.overlay
                                        {
                                            form.pending_remove = Some(remove_remote.clone());
                                            view.overlay_focus.focus(window, cx);
                                            cx.notify();
                                        }
                                    }))
                                }),
                        )
                }))
                .into_any_element(),
            Some(_) => {
                empty(tr("当前仓库未配置任何远端", "No remotes configured")).into_any_element()
            }
            None if state.remotes_loading => {
                empty(tr("正在读取远端配置…", "Loading remotes…")).into_any_element()
            }
            None => empty(tr("无法读取远端配置", "Unable to load remotes")).into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr(
                "管理远端仓库（Remotes）",
                "Manage Remotes",
            )))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&form.target.root)
                    .display()
                    .to_string(),
            ))
            .child(list_view)
            .child(
                div()
                    .p(px(9.))
                    .rounded(px(6.))
                    .bg(rgb(theme().card))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme().muted))
                            .child(tr("添加或更新远端", "Add or Update Remote")),
                    )
                    .child(form.name_input.clone())
                    .child(form.url_input.clone())
                    .children(
                        form.error
                            .clone()
                            .map(|err| div().text_color(rgb(theme().error)).child(err)),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(6.))
                            .child(
                                command_button(
                                    "add-remote-btn",
                                    tr("添加远端", "Add Remote"),
                                    true,
                                    writable,
                                )
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(|view, _, _, cx| {
                                        view.submit_remote_upsert(false, cx);
                                    }))
                                }),
                            )
                            .child(
                                command_button(
                                    "update-remote-btn",
                                    tr("更新已有地址", "Update URL"),
                                    false,
                                    writable,
                                )
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(|view, _, _, cx| {
                                        view.submit_remote_upsert(true, cx);
                                    }))
                                }),
                            ),
                    ),
            )
            .child(
                div().flex().justify_end().child(
                    text_button("close-remotes", tr("完成", "Done"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ),
                ),
            )
    }

    fn submit_remote_upsert(&mut self, update_existing: bool, cx: &mut Context<Self>) {
        if !self.daily_can_write() {
            return;
        }
        let active_target = self.active_worktree().cloned();
        let Some(Overlay::Dialog(Dialog::Remotes(form))) = &mut self.overlay else {
            return;
        };
        if active_target.as_ref() != Some(&form.target) {
            return;
        }
        if form.name_input.read(cx).is_composing() || form.url_input.read(cx).is_composing() {
            return;
        }
        let name = form.name_input.read(cx).text().trim().to_owned();
        let url = form.url_input.read(cx).text().trim().to_owned();
        if name.is_empty() || url.is_empty() {
            form.error = Some(tr("请填写远端名称与地址", "Enter both remote name and URL").into());
            cx.notify();
            return;
        }
        form.error = None;
        let target = form.target.clone();
        form.name_input.update(cx, TextField::reset);
        form.url_input.update(cx, TextField::reset);
        let action = if update_existing {
            RepoOpAction::SetRemoteUrl {
                target,
                name,
                fetch_url: url,
                push_url: None,
            }
        } else {
            RepoOpAction::AddRemote { target, name, url }
        };
        self.dispatch_repo_op(action, cx);
    }

    pub(super) fn open_file_inspect_dialog(
        &mut self,
        revision: String,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_inspect_dialog_mode(revision, path, true, window, cx);
    }

    pub(super) fn open_file_inspect_dialog_mode(
        &mut self,
        revision: String,
        path: PathBuf,
        show_blame: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        let filter_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "过滤作者 / Hash / 代码，或输入 :行号 跳转…",
                    "Filter author / hash / code, or :line to jump…",
                ),
                String::new(),
                false,
                cx,
            )
        });
        cx.subscribe(&filter_input, |_, _, _: &text_field::Changed, cx| {
            cx.notify()
        })
        .detach();
        self.open_confirmation(
            Dialog::FileInspect(FileInspectDialog {
                target: target.clone(),
                revision: revision.clone(),
                path: path.clone(),
                show_blame,
                filter_input,
                selected_oid: None,
                blame_scroll: UniformListScrollHandle::new(),
                history_scroll: UniformListScrollHandle::new(),
                cache: Rc::new(RefCell::new(None)),
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(
            RepoOpAction::LoadFileInspect {
                target,
                revision,
                path,
            },
            cx,
        );
    }

    pub(super) fn open_compare_revisions_dialog(
        &mut self,
        from_oid: String,
        to_oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_compare_revisions_labeled(from_oid, to_oid, None, None, window, cx);
    }

    pub(super) fn open_compare_revisions_labeled(
        &mut self,
        from_oid: String,
        to_oid: String,
        from_label: Option<String>,
        to_label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::CompareRevisions(CompareRevisionsDialog {
                target: target.clone(),
                from_oid: from_oid.clone(),
                to_oid: to_oid.clone(),
                from_label,
                to_label,
                to_working_tree: false,
                files_scroll: UniformListScrollHandle::new(),
                diff_scroll: UniformListScrollHandle::new(),
                diff_cache: RefCell::new(CompareDiffLinesCache::default()),
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(
            RepoOpAction::LoadCompareRevisions {
                target,
                from_oid,
                to_oid,
            },
            cx,
        );
    }

    pub(super) fn open_compare_working_tree_dialog(
        &mut self,
        from_oid: String,
        from_label: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::CompareRevisions(CompareRevisionsDialog {
                target: target.clone(),
                from_oid: from_oid.clone(),
                to_oid: String::new(),
                from_label: Some(from_label),
                to_label: Some(tr("当前工作树", "Working Tree").to_owned()),
                to_working_tree: true,
                files_scroll: UniformListScrollHandle::new(),
                diff_scroll: UniformListScrollHandle::new(),
                diff_cache: RefCell::new(CompareDiffLinesCache::default()),
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(
            RepoOpAction::LoadCompareWorkingTree { target, from_oid },
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_blame_commit(
        &mut self,
        target: WorktreeTarget,
        oid: &str,
        short_oid: &str,
        path: PathBuf,
        force_diff_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlay(window, cx);
        let in_loaded_log = !force_diff_tab && self.workspace.commits.iter().any(|c| c.oid == oid);
        if in_loaded_log {
            self.custom_tabs.active_id = None;
            self.deactivate_other_main_panes(cx);
            self.jump_to_commit_oid(oid, cx);
            return;
        }
        // Commit is older than the loaded log window or user held ⌘/Ctrl:
        // open its exact file diff in a dedicated tab so clicking a Blame hash never dead-ends.
        self.open_commit_file_diff_tab(
            target,
            vec![oid.to_owned()],
            ChangedFile {
                path,
                status: "M".to_owned(),
                previous_path: None,
            },
            None,
            cx,
        );
        if !force_diff_tab {
            self.notice = Some(if is_zh() {
                format!("提交 {short_oid} 超出当前日志加载范围，已在新标签页打开该提交的文件差异")
            } else {
                format!(
                    "Commit {short_oid} is outside loaded log; opened its file diff in a new tab"
                )
            });
            cx.notify();
        }
    }

    pub(super) fn file_inspect_dialog(
        &self,
        dialog: &FileInspectDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let data = state
            .file_inspect
            .as_ref()
            .filter(|d| d.target == dialog.target && d.path == dialog.path);
        let body_h = (viewport_height * 0.66).clamp(px(300.), px(640.));
        let light = app_theme::is_light();

        // Lazily build O(N) precomputed cache once per `(FileInspectData, theme)` and kick off
        // background `syntect` syntax highlighting so rendering is strictly O(viewport) / 120 FPS.
        let cached: Option<Rc<FileInspectViewCache>> = data.map(|inspect| {
            let ptr = Arc::as_ptr(inspect) as usize;
            let mut slot = dialog.cache.borrow_mut();
            let needs_rebuild = slot
                .as_ref()
                .is_none_or(|c| c.data_ptr != ptr || c.light != light);
            if needs_rebuild {
                let (view_cache, highlight_lines) = FileInspectViewCache::build(inspect, light);
                let rc = Rc::new(view_cache);
                if !highlight_lines.is_empty() {
                    let weak_syntax = Rc::downgrade(&rc.syntax);
                    let path_for_bg = dialog.path.clone();
                    cx.spawn(async move |this, cx| {
                        let spans = cx
                            .background_executor()
                            .spawn(async move {
                                let refs: Vec<&str> =
                                    highlight_lines.iter().map(String::as_str).collect();
                                syntax::highlight_code_lines_for_theme(&path_for_bg, &refs, light)
                            })
                            .await;
                        let _ = this.update(cx, |_, cx| {
                            if let Some(cell) = weak_syntax.upgrade() {
                                let _ = cell.set(spans);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                *slot = Some(rc.clone());
                rc
            } else {
                slot.as_ref().unwrap().clone()
            }
        });

        let query = dialog.filter_input.read(cx).text().to_owned();
        let (jumped_idx, filtered_blame, filtered_history) = match (data, cached.as_ref()) {
            (Some(inspect), Some(c)) => c.ensure_filter(&query, inspect, &dialog.blame_scroll),
            _ => (None, None, None),
        };
        let is_filtering_blame = filtered_blame.is_some();
        let is_filtering_history = filtered_history.is_some();

        let blame_total = cached.as_ref().map_or(0, |c| c.rows.len());
        let blame_visible = filtered_blame.as_ref().map_or(blame_total, |v| v.len());
        let history_total = data.map_or(0, |d| d.commits.len());
        let history_visible = filtered_history.as_ref().map_or(history_total, |v| v.len());

        let selected_oid = dialog.selected_oid.clone();
        let selected_summary = selected_oid
            .as_deref()
            .and_then(|oid| cached.as_ref().and_then(|c| c.commits.get(oid)));

        let body: AnyElement = match (data, cached.clone()) {
            (Some(_), Some(view_cache)) if dialog.show_blame => {
                if blame_visible == 0 {
                    div()
                        .h(body_h)
                        .rounded(px(8.))
                        .bg(rgb(theme().panel))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .child(empty(if blame_total == 0 {
                            tr(
                                "当前修订没有可显示的 Blame 归属信息",
                                "No Blame annotations available for this revision",
                            )
                        } else {
                            tr(
                                "没有匹配当前筛选条件的 Blame 行",
                                "No Blame lines match filter",
                            )
                        }))
                        .into_any_element()
                } else {
                    let list_cache = view_cache.clone();
                    let list_filtered = filtered_blame;
                    let list_selected = selected_oid.clone();
                    let blame_target = dialog.target.clone();
                    let blame_file_path = dialog.path.clone();
                    let weak_view = cx.entity().downgrade();
                    let blame_header = div()
                        .h(px(26.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .bg(rgb(theme().sidebar_bg))
                        .border_b_1()
                        .border_color(rgb(theme().border))
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme().muted))
                        .child(div().w(px(3.)).h_full().flex_shrink_0())
                        .child(
                            div()
                                .w(px(74.))
                                .px(px(6.))
                                .flex_shrink_0()
                                .child(tr("提交", "Commit")),
                        )
                        .child(
                            div()
                                .w(px(96.))
                                .px(px(4.))
                                .flex_shrink_0()
                                .child(tr("作者", "Author")),
                        )
                        .child(
                            div()
                                .w(px(84.))
                                .px(px(4.))
                                .flex_shrink_0()
                                .child(tr("日期", "Date")),
                        )
                        .child(
                            div()
                                .w(px(52.))
                                .pr(px(8.))
                                .flex_shrink_0()
                                .border_l_1()
                                .border_r_1()
                                .border_color(rgb(theme().border))
                                .text_align(gpui::TextAlign::Right)
                                .child(tr("行号", "Line")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(10.))
                                .child(tr("代码内容", "Code")),
                        );

                    let list = uniform_list(
                        "file-inspect-blame-list",
                        blame_visible,
                        move |range: Range<usize>, _, _| {
                            let t = theme();
                            let palette = t.editor_blame_palette;
                            let syntax_ready = list_cache.syntax.get();
                            range
                                .filter_map(|visible_idx| {
                                    let raw_idx = match list_filtered.as_deref() {
                                        Some(indices) => *indices.get(visible_idx)?,
                                        None => visible_idx,
                                    };
                                    let row = list_cache.rows.get(raw_idx)?;
                                    let is_selected_commit =
                                        list_selected.as_deref() == Some(row.oid.as_str());
                                    let is_jumped = jumped_idx == Some(raw_idx);
                                    let show_meta =
                                        !row.same_as_prev || is_filtering_blame || visible_idx == 0;
                                    let show_group_rule =
                                        !row.same_as_prev && visible_idx > 0 && !is_filtering_blame;
                                    let heat_color = palette[row.age_bucket.min(palette.len() - 1)];

                                    let row_bg = if is_jumped {
                                        t.warn_bg
                                    } else if is_selected_commit {
                                        t.active
                                    } else {
                                        t.panel
                                    };
                                    let meta_bg =
                                        if is_selected_commit { t.active } else { t.card };
                                    let gutter_bg = if is_jumped {
                                        t.warn_bg
                                    } else if is_selected_commit {
                                        t.active
                                    } else {
                                        t.editor_gutter_bg
                                    };

                                    let code_el: AnyElement = match syntax_ready
                                        .and_then(|all| all.get(raw_idx))
                                    {
                                        Some(spans) if !spans.is_empty() => {
                                            let text = row.display_content.as_ref();
                                            let highlights: Vec<(Range<usize>, HighlightStyle)> =
                                                spans
                                                    .iter()
                                                    .filter(|s| {
                                                        s.start < s.end
                                                            && s.end <= text.len()
                                                            && text.is_char_boundary(s.start)
                                                            && text.is_char_boundary(s.end)
                                                    })
                                                    .map(|s| {
                                                        (
                                                            s.start..s.end,
                                                            HighlightStyle {
                                                                color: Some(rgb(s.color).into()),
                                                                font_weight: s
                                                                    .bold
                                                                    .then_some(FontWeight::BOLD),
                                                                font_style: s
                                                                    .italic
                                                                    .then_some(FontStyle::Italic),
                                                                ..Default::default()
                                                            },
                                                        )
                                                    })
                                                    .collect();
                                            if highlights.is_empty() {
                                                row.display_content.clone().into_any_element()
                                            } else {
                                                StyledText::new(row.display_content.clone())
                                                    .with_highlights(highlights)
                                                    .into_any_element()
                                            }
                                        }
                                        _ => row.display_content.clone().into_any_element(),
                                    };

                                    let click_oid = row.oid.clone();
                                    let click_view = weak_view.clone();
                                    let hash_cell: AnyElement = if show_meta {
                                        let nav_oid = row.oid.clone();
                                        let nav_short = row.short_oid.clone();
                                        let nav_view = weak_view.clone();
                                        let nav_target = blame_target.clone();
                                        let nav_path = blame_file_path.clone();
                                        let hash_tip = if let Some(meta) =
                                            list_cache.commits.get(row.oid.as_str())
                                        {
                                            let mod_key = if cfg!(target_os = "macos") {
                                                "⌘"
                                            } else {
                                                "Ctrl+"
                                            };
                                            if meta.summary.is_empty() {
                                                if is_zh() {
                                                    format!(
                                                        "{} · {} · {}（归属 {} 行）\n点击查看提交 · {mod_key}点击查看此文件差异",
                                                        meta.short_oid,
                                                        meta.author,
                                                        meta.date,
                                                        meta.line_count
                                                    )
                                                } else {
                                                    format!(
                                                        "{} · {} · {} ({} lines)\nClick to locate commit · {mod_key}Click to open file diff",
                                                        meta.short_oid,
                                                        meta.author,
                                                        meta.date,
                                                        meta.line_count
                                                    )
                                                }
                                            } else if is_zh() {
                                                format!(
                                                    "{}  {}\n{} · {}（归属 {} 行）· 点击定位提交 / {mod_key}点击看差异",
                                                    meta.short_oid,
                                                    meta.summary,
                                                    meta.author,
                                                    meta.date,
                                                    meta.line_count
                                                )
                                            } else {
                                                format!(
                                                    "{}  {}\n{} · {} ({} lines) · Click to locate / {mod_key}Click for diff",
                                                    meta.short_oid,
                                                    meta.summary,
                                                    meta.author,
                                                    meta.date,
                                                    meta.line_count
                                                )
                                            }
                                        } else {
                                            tr(
                                                "点击定位此提交或查看差异",
                                                "Click to locate commit or view diff",
                                            )
                                            .to_owned()
                                        };
                                        div()
                                            .w(px(74.))
                                            .px(px(4.))
                                            .h_full()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .child(
                                                div()
                                                    .id(("blame-oid-link", raw_idx))
                                                    .role(Role::Button)
                                                    .aria_label(hash_tip.clone())
                                                    .px(px(4.))
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .font_family(mono_font())
                                                    .text_color(rgb(if is_selected_commit {
                                                        t.brand_text
                                                    } else {
                                                        t.link
                                                    }))
                                                    .hover(move |s| {
                                                        s.bg(rgb(t.accent_bg))
                                                            .text_color(rgb(t.link))
                                                            .underline()
                                                    })
                                                    .tooltip(tooltip(hash_tip))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        |_, _, cx| {
                                                            cx.stop_propagation();
                                                        },
                                                    )
                                                    .on_click(move |event, window, cx| {
                                                        cx.stop_propagation();
                                                        let mods = event.modifiers();
                                                        let force_diff =
                                                            mods.platform || mods.control;
                                                        let _ =
                                                            nav_view.update(cx, |view, cx| {
                                                                view.open_blame_commit(
                                                                    nav_target.clone(),
                                                                    &nav_oid,
                                                                    nav_short.as_ref(),
                                                                    nav_path.clone(),
                                                                    force_diff,
                                                                    window,
                                                                    cx,
                                                                );
                                                            });
                                                    })
                                                    .child(row.short_oid.clone()),
                                            )
                                            .into_any_element()
                                    } else {
                                        div()
                                            .w(px(74.))
                                            .px(px(6.))
                                            .flex_shrink_0()
                                            .into_any_element()
                                    };
                                    Some(
                                        div()
                                            .id(("blame-row", raw_idx))
                                            .h(px(22.))
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .bg(rgb(row_bg))
                                            .when(show_group_rule, |r| {
                                                r.border_t_1().border_color(rgb(t.border))
                                            })
                                            .hover(move |s| {
                                                if is_selected_commit {
                                                    s.bg(rgb(t.active))
                                                } else {
                                                    s.bg(rgb(t.hover))
                                                }
                                            })
                                            .on_click(move |_, _, cx| {
                                                let _ = click_view.update(cx, |view, cx| {
                                                    if let Some(Overlay::Dialog(
                                                        Dialog::FileInspect(d),
                                                    )) = &mut view.overlay
                                                    {
                                                        if d.selected_oid.as_deref()
                                                            == Some(click_oid.as_str())
                                                        {
                                                            d.selected_oid = None;
                                                        } else {
                                                            d.selected_oid =
                                                                Some(click_oid.clone());
                                                        }
                                                        cx.notify();
                                                    }
                                                });
                                            })
                                            // 3px age heatmap bar
                                            .child(
                                                div()
                                                    .w(px(3.))
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .bg(rgb(heat_color)),
                                            )
                                            // Commit / Author / Date metadata gutter
                                            .child(
                                                div()
                                                    .h_full()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .bg(rgb(meta_bg))
                                                    .text_size(px(11.5))
                                                    .child(hash_cell)
                                                    .child(
                                                        elide(if show_meta {
                                                            row.author.clone()
                                                        } else {
                                                            SharedString::default()
                                                        })
                                                        .w(px(96.))
                                                        .px(px(4.))
                                                        .flex_shrink_0()
                                                        .text_color(rgb(t.muted)),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(px(84.))
                                                            .px(px(4.))
                                                            .flex_shrink_0()
                                                            .font_family(mono_font())
                                                            .text_size(px(11.))
                                                            .text_color(rgb(t.subtle))
                                                            .child(if show_meta {
                                                                row.date.clone()
                                                            } else {
                                                                SharedString::default()
                                                            }),
                                                    ),
                                            )
                                            // Line number gutter
                                            .child(
                                                div()
                                                    .w(px(52.))
                                                    .h_full()
                                                    .pr(px(8.))
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .justify_end()
                                                    .bg(rgb(gutter_bg))
                                                    .border_l_1()
                                                    .border_r_1()
                                                    .border_color(rgb(t.editor_gutter_border))
                                                    .font_family(mono_font())
                                                    .text_size(px(11.))
                                                    .text_color(rgb(t.editor_line_num))
                                                    .child(row.line_no_str.clone()),
                                            )
                                            // Syntax-highlighted code content
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .h_full()
                                                    .px(px(10.))
                                                    .flex()
                                                    .items_center()
                                                    .overflow_hidden()
                                                    .font_family(mono_font())
                                                    .text_size(px(12.))
                                                    .text_color(rgb(t.text))
                                                    .child(code_el),
                                            )
                                            .into_any_element(),
                                    )
                                })
                                .collect::<Vec<_>>()
                        },
                    )
                    .track_scroll(&dialog.blame_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full();

                    div()
                        .h(body_h)
                        .flex()
                        .flex_col()
                        .rounded(px(8.))
                        .overflow_hidden()
                        .bg(rgb(theme().panel))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .child(blame_header)
                        .child(list)
                        .into_any_element()
                }
            }
            (Some(inspect), _) => {
                if history_visible == 0 {
                    div()
                        .h(body_h)
                        .rounded(px(8.))
                        .bg(rgb(theme().panel))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .child(empty(if history_total == 0 {
                            tr(
                                "没有找到该文件的提交历史",
                                "No commit history found for this file",
                            )
                        } else {
                            tr("没有匹配当前筛选条件的提交记录", "No commits match filter")
                        }))
                        .into_any_element()
                } else {
                    let commits_arc = inspect.clone();
                    let list_filtered = filtered_history;
                    let list_selected = selected_oid.clone();
                    let file_path = dialog.path.clone();
                    let target_wt = dialog.target.clone();
                    let weak_view = cx.entity().downgrade();

                    let list = uniform_list(
                        "file-inspect-history-list",
                        history_visible,
                        move |range: Range<usize>, _, _| {
                            let t = theme();
                            range
                                .filter_map(|visible_idx| {
                                    let raw_idx = match list_filtered.as_deref() {
                                        Some(indices) => *indices.get(visible_idx)?,
                                        None => visible_idx,
                                    };
                                    let c = commits_arc.commits.get(raw_idx)?;
                                    let short = c.oid.get(..8).unwrap_or(&c.oid).to_owned();
                                    let is_selected =
                                        list_selected.as_deref() == Some(c.oid.as_str());
                                    let avatar_bg = blame_avatar_color(&c.author);
                                    let initials = blame_author_initials(&c.author);

                                    let sel_oid = c.oid.clone();
                                    let sel_view = weak_view.clone();
                                    let jump_oid = c.oid.clone();
                                    let jump_view = weak_view.clone();
                                    let cmp_oid = c.oid.clone();
                                    let cmp_target = target_wt.clone();
                                    let cmp_path = file_path.clone();
                                    let cmp_view = weak_view.clone();
                                    let rev_oid = c.oid.clone();
                                    let rev_target = target_wt.clone();
                                    let rev_path = file_path.clone();
                                    let rev_view = weak_view.clone();

                                    Some(
                                        div()
                                            .id(("file-hist-row", raw_idx))
                                            .h(px(40.))
                                            .w_full()
                                            .px(px(10.))
                                            .flex()
                                            .items_center()
                                            .gap(px(10.))
                                            .overflow_hidden()
                                            .bg(rgb(if is_selected { t.active } else { t.panel }))
                                            .border_b_1()
                                            .border_color(rgb(t.border))
                                            .hover(move |s| {
                                                s.bg(rgb(if is_selected {
                                                    t.active
                                                } else {
                                                    t.hover
                                                }))
                                            })
                                            .on_click(move |_, _, cx| {
                                                let _ = sel_view.update(cx, |view, cx| {
                                                    if let Some(Overlay::Dialog(
                                                        Dialog::FileInspect(d),
                                                    )) = &mut view.overlay
                                                    {
                                                        d.selected_oid = Some(sel_oid.clone());
                                                        cx.notify();
                                                    }
                                                });
                                            })
                                            .child(
                                                div()
                                                    .size(px(22.))
                                                    .flex_shrink_0()
                                                    .rounded(px(999.))
                                                    .bg(rgb(avatar_bg))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(t.avatar_fg))
                                                    .child(initials),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .justify_center()
                                                    .gap(px(1.))
                                                    .child(
                                                        elide(c.subject.clone())
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(8.))
                                                            .text_size(px(11.))
                                                            .text_color(rgb(t.subtle))
                                                            .child(
                                                                div()
                                                                    .font_family(mono_font())
                                                                    .text_color(rgb(t.link))
                                                                    .child(short),
                                                            )
                                                            .child(c.author.clone())
                                                            .child("·")
                                                            .child(c.date.clone()),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_shrink_0()
                                                    .items_center()
                                                    .gap(px(5.))
                                                    .child(
                                                        command_button(
                                                            ("fh-cmp", raw_idx),
                                                            tr("与本地比较", "Compare Local"),
                                                            false,
                                                            true,
                                                        )
                                                        .h(px(22.))
                                                        .px(px(7.))
                                                        .on_click(move |_, window, cx| {
                                                            cx.stop_propagation();
                                                            let _ =
                                                                cmp_view.update(cx, |view, cx| {
                                                                    view.close_overlay(window, cx);
                                                                    view.open_local_compare_tab(
                                                                        cmp_target.clone(),
                                                                        vec![cmp_oid.clone()],
                                                                        ChangedFile {
                                                                            path: cmp_path.clone(),
                                                                            status: "M".to_owned(),
                                                                            previous_path: None,
                                                                        },
                                                                        false,
                                                                        None,
                                                                        cx,
                                                                    );
                                                                });
                                                        }),
                                                    )
                                                    .child(
                                                        command_button(
                                                            ("fh-rev", raw_idx),
                                                            tr("查看版本", "Open Version"),
                                                            false,
                                                            true,
                                                        )
                                                        .h(px(22.))
                                                        .px(px(7.))
                                                        .on_click(move |_, window, cx| {
                                                            cx.stop_propagation();
                                                            let _ =
                                                                rev_view.update(cx, |view, cx| {
                                                                    view.close_overlay(window, cx);
                                                                    view.open_repo_version_tab(
                                                                        rev_target.clone(),
                                                                        rev_oid.clone(),
                                                                        rev_path.clone(),
                                                                        cx,
                                                                    );
                                                                });
                                                        }),
                                                    )
                                                    .child(
                                                        command_button(
                                                            ("fh-jump", raw_idx),
                                                            tr("定位提交", "Locate"),
                                                            false,
                                                            true,
                                                        )
                                                        .h(px(22.))
                                                        .px(px(7.))
                                                        .on_click(move |_, window, cx| {
                                                            cx.stop_propagation();
                                                            let _ =
                                                                jump_view.update(cx, |view, cx| {
                                                                    view.close_overlay(window, cx);
                                                                    view.jump_to_commit_oid(
                                                                        &jump_oid, cx,
                                                                    );
                                                                });
                                                        }),
                                                    ),
                                            )
                                            .into_any_element(),
                                    )
                                })
                                .collect::<Vec<_>>()
                        },
                    )
                    .track_scroll(&dialog.history_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full();

                    div()
                        .h(body_h)
                        .flex()
                        .flex_col()
                        .rounded(px(8.))
                        .overflow_hidden()
                        .bg(rgb(theme().panel))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .child(list)
                        .into_any_element()
                }
            }
            (None, _) if state.file_inspect_loading => div()
                .h(body_h)
                .rounded(px(8.))
                .bg(rgb(theme().panel))
                .border_1()
                .border_color(rgb(theme().border))
                .child(empty(tr(
                    "正在并行读取文件历史与 Blame 归属…",
                    "Loading file history and Blame annotations…",
                )))
                .into_any_element(),
            (None, _) => div()
                .h(body_h)
                .rounded(px(8.))
                .bg(rgb(theme().panel))
                .border_1()
                .border_color(rgb(theme().border))
                .child(empty(tr("无法读取文件信息", "Unable to read file info")))
                .into_any_element(),
        };

        let rev_short = dialog
            .revision
            .get(..8)
            .unwrap_or(&dialog.revision)
            .to_owned();
        let file_name = dialog
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dialog.path.display().to_string());
        let blame_tab_label = if blame_total > 0 {
            if is_zh() {
                format!("Blame 归属 · {blame_total} 行")
            } else {
                format!("Blame · {blame_total} lines")
            }
        } else {
            tr("Blame 归属", "Blame").to_owned()
        };
        let history_tab_label = if history_total > 0 {
            if is_zh() {
                format!("文件历史 · {history_total} 条")
            } else {
                format!("History · {history_total}")
            }
        } else {
            tr("文件历史", "File History").to_owned()
        };

        let filter_badge = if dialog.show_blame && is_filtering_blame {
            Some(if is_zh() {
                format!("匹配 {blame_visible} / {blame_total} 行")
            } else {
                format!("{blame_visible} / {blame_total} lines")
            })
        } else if !dialog.show_blame && is_filtering_history {
            Some(if is_zh() {
                format!("匹配 {history_visible} / {history_total} 条")
            } else {
                format!("{history_visible} / {history_total} commits")
            })
        } else {
            None
        };

        let selected_footer: AnyElement = if let Some(oid) = selected_oid.clone() {
            let (short, author, date, summary, line_cnt) = match selected_summary {
                Some(s) => (
                    s.short_oid.clone(),
                    s.author.clone(),
                    s.date.clone(),
                    s.summary.clone(),
                    Some(s.line_count),
                ),
                None => {
                    let c = data.and_then(|d| d.commits.iter().find(|c| c.oid == oid));
                    (
                        SharedString::from(oid.get(..8).unwrap_or(&oid).to_owned()),
                        SharedString::from(c.map_or("", |c| c.author.as_str()).to_owned()),
                        SharedString::from(c.map_or("", |c| c.date.as_str()).to_owned()),
                        SharedString::from(c.map_or("", |c| c.subject.as_str()).to_owned()),
                        None,
                    )
                }
            };
            let copy_oid = oid.clone();
            let jump_oid = oid;
            let jump_short = short.clone();
            let jump_target = dialog.target.clone();
            let jump_path = dialog.path.clone();
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(pill(
                    short,
                    theme().brand_bg,
                    theme().brand_border,
                    theme().brand_text,
                ))
                .child(
                    elide(if summary.is_empty() {
                        format!("{author} · {date}")
                    } else {
                        format!("{summary}  —  {author} · {date}")
                    })
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(rgb(theme().text)),
                )
                .when_some(line_cnt, |bar, n| {
                    bar.child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.))
                            .text_color(rgb(theme().subtle))
                            .child(if is_zh() {
                                format!("归属 {n} 行")
                            } else {
                                format!("{n} lines")
                            }),
                    )
                })
                .child(
                    command_button(
                        "inspect-copy-oid",
                        tr("复制 Hash", "Copy Hash"),
                        false,
                        true,
                    )
                    .h(px(24.))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_oid.clone()));
                        view.notice = Some(tr("已复制提交 Hash", "Copied commit hash").to_owned());
                        cx.notify();
                    })),
                )
                .child(
                    command_button(
                        "inspect-jump-log",
                        tr("在日志中定位", "Locate in Log"),
                        false,
                        true,
                    )
                    .h(px(24.))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_blame_commit(
                            jump_target.clone(),
                            &jump_oid,
                            jump_short.as_ref(),
                            jump_path.clone(),
                            false,
                            window,
                            cx,
                        );
                    })),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.5))
                .text_color(rgb(theme().subtle))
                .child(tr(
                    concat!(
                        "点击蓝色提交 Hash 直达该提交（",
                        primary_key!(),
                        "点击新标签页看差异）· 点击行内高亮同提交归属行 · 输入 :行号 跳行"
                    ),
                    concat!(
                        "Click commit hash to open commit (",
                        primary_key!(),
                        "Click for diff tab) · Click row to highlight commit · Type :line to jump"
                    ),
                ))
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            // Header row: file icon, file name, revision pill, relative path, close X
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(file_type_icon(&dialog.path))
                    .child(dialog_heading(file_name))
                    .child(pill(
                        rev_short,
                        theme().accent_bg,
                        theme().accent_border,
                        theme().link,
                    ))
                    .child(
                        elide(dialog.path.display().to_string())
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(rgb(theme().muted)),
                    )
                    .child(
                        icon_button("close-file-inspect-x", Icon::Close, tr("关闭", "Close"))
                            .size(px(24.))
                            .on_click(
                                cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                            ),
                    ),
            )
            // Control bar: segmented tabs + live search/jump input + match count
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .p(px(2.))
                            .gap(px(2.))
                            .rounded(px(6.))
                            .bg(rgb(theme().sidebar_bg))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .child(
                                command_button(
                                    "inspect-tab-blame",
                                    blame_tab_label,
                                    dialog.show_blame,
                                    true,
                                )
                                .h(px(24.))
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        if let Some(Overlay::Dialog(Dialog::FileInspect(d))) =
                                            &mut view.overlay
                                        {
                                            d.show_blame = true;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                command_button(
                                    "inspect-tab-history",
                                    history_tab_label,
                                    !dialog.show_blame,
                                    true,
                                )
                                .h(px(24.))
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        if let Some(Overlay::Dialog(Dialog::FileInspect(d))) =
                                            &mut view.overlay
                                        {
                                            d.show_blame = false;
                                            cx.notify();
                                        }
                                    },
                                )),
                            ),
                    )
                    .child(div().flex_1())
                    .children(filter_badge.map(|badge| {
                        div()
                            .flex_shrink_0()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .bg(rgb(theme().card))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .text_size(px(11.))
                            .text_color(rgb(theme().muted))
                            .child(badge)
                    }))
                    .when(selected_oid.is_some(), |bar| {
                        bar.child(
                            command_button(
                                "inspect-clear-sel",
                                tr("清除高亮", "Clear Highlight"),
                                false,
                                true,
                            )
                            .h(px(24.))
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(Overlay::Dialog(Dialog::FileInspect(d))) =
                                    &mut view.overlay
                                {
                                    d.selected_oid = None;
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .child(
                        div()
                            .w(px(270.))
                            .flex_shrink_0()
                            .child(dialog.filter_input.clone()),
                    ),
            )
            .child(body)
            // Bottom status & action bar
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .pt(px(2.))
                    .child(selected_footer)
                    .child(
                        text_button("close-file-inspect", tr("关闭", "Close"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    ),
            )
    }

    pub(super) fn compare_revisions_dialog(
        &self,
        dialog: &CompareRevisionsDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let data = state.compare.as_ref().filter(|c| {
            c.target == dialog.target
                && c.from_oid == dialog.from_oid
                && c.to_oid == dialog.to_oid
                && c.to_working_tree == dialog.to_working_tree
        });
        let body_h = (viewport_height * 0.56).clamp(px(220.), px(480.));
        let from_short = dialog.from_label.clone().unwrap_or_else(|| {
            dialog
                .from_oid
                .get(..8)
                .unwrap_or(&dialog.from_oid)
                .to_owned()
        });
        let to_short = dialog.to_label.clone().unwrap_or_else(|| {
            if dialog.to_working_tree {
                tr("当前工作树", "Working Tree").to_owned()
            } else {
                dialog.to_oid.get(..8).unwrap_or(&dialog.to_oid).to_owned()
            }
        });
        let to_wt = dialog.to_working_tree;

        let body: AnyElement = match data {
            Some(data) => {
                let left_content: AnyElement = if data.files.is_empty() {
                    empty(if to_wt {
                        tr(
                            "与当前工作树没有文件差异",
                            "No differences with Working Tree",
                        )
                    } else {
                        tr(
                            "两次修订之间没有文件差异",
                            "No file differences between revisions",
                        )
                    })
                    .into_any_element()
                } else {
                    let file_count = data.files.len();
                    let weak_view = cx.weak_entity();
                    let target = dialog.target.clone();
                    let from_oid = dialog.from_oid.clone();
                    let to_oid = dialog.to_oid.clone();
                    uniform_list("compare-file-list", file_count, move |range, window, cx| {
                        let Some(entity) = weak_view.upgrade() else {
                            return Vec::new();
                        };
                        let view = entity.read(cx);
                        let Some(cmp) = view.workspace.repo_ops.compare.as_ref().filter(|c| {
                            c.target == target
                                && c.from_oid == from_oid
                                && c.to_oid == to_oid
                                && c.to_working_tree == to_wt
                        }) else {
                            return Vec::new();
                        };
                        range
                            .filter_map(|idx| {
                                let file = cmp.files.get(idx)?;
                                let selected = cmp.selected_file.as_ref() == Some(file);
                                let color = match file.status.as_bytes().first() {
                                    Some(b'A') => theme().success,
                                    Some(b'D') => theme().error,
                                    Some(b'R' | b'C') => theme().warning,
                                    _ => theme().link,
                                };
                                let click_target = target.clone();
                                let click_from = from_oid.clone();
                                let click_to = to_oid.clone();
                                let click_file = file.clone();
                                Some(
                                    div()
                                        .id(("compare-file", idx))
                                        .h(px(26.))
                                        .px(px(6.))
                                        .rounded(px(4.))
                                        .when(selected, |r| r.bg(rgb(theme().active)))
                                        .hover(move |s| {
                                            s.bg(rgb(if selected {
                                                theme().active
                                            } else {
                                                theme().hover
                                            }))
                                        })
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .w(px(18.))
                                                .flex_shrink_0()
                                                .text_size(px(10.5))
                                                .text_color(rgb(color))
                                                .child(file.status.clone()),
                                        )
                                        .child(elide(file.path.display().to_string()).flex_1())
                                        .on_click(window.listener_for(
                                            &entity,
                                            move |view, _, _, cx| {
                                                if to_wt {
                                                    view.dispatch_repo_op(
                                                        RepoOpAction::LoadCompareWorkingTreeDiff {
                                                            target: click_target.clone(),
                                                            from_oid: click_from.clone(),
                                                            file: click_file.clone(),
                                                        },
                                                        cx,
                                                    );
                                                } else {
                                                    view.dispatch_repo_op(
                                                        RepoOpAction::LoadCompareDiff {
                                                            target: click_target.clone(),
                                                            from_oid: click_from.clone(),
                                                            to_oid: click_to.clone(),
                                                            file: click_file.clone(),
                                                        },
                                                        cx,
                                                    );
                                                }
                                            },
                                        ))
                                        .into_any_element(),
                                )
                            })
                            .collect()
                    })
                    .track_scroll(&dialog.files_scroll)
                    .size_full()
                    .into_any_element()
                };

                let left = div()
                    .w(px(240.))
                    .h(body_h)
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .bg(rgb(theme().panel))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .p(px(5.))
                    .child(left_content);

                let right_content: AnyElement = if state.compare_diff_loading {
                    div()
                        .p(px(4.))
                        .text_color(rgb(theme().subtle))
                        .child(tr("正在读取差异…", "Loading diff…"))
                        .into_any_element()
                } else if let Some(diff) = &data.diff {
                    let cached_lines: Rc<Vec<CompareDiffLine>> = {
                        let ptr = diff.as_ptr() as usize;
                        let len = diff.len();
                        let mut cache = dialog.diff_cache.borrow_mut();
                        if cache.diff_ptr == ptr && cache.diff_len == len {
                            Rc::clone(&cache.lines)
                        } else {
                            let parsed: Vec<CompareDiffLine> = diff
                                .lines()
                                .map(|line| {
                                    let kind = if line.starts_with("@@") {
                                        CompareDiffLineKind::Hunk
                                    } else if line.starts_with('+') && !line.starts_with("+++") {
                                        CompareDiffLineKind::Add
                                    } else if line.starts_with('-') && !line.starts_with("---") {
                                        CompareDiffLineKind::Del
                                    } else if line.starts_with("diff ")
                                        || line.starts_with("index ")
                                        || line.starts_with("---")
                                        || line.starts_with("+++")
                                    {
                                        CompareDiffLineKind::Meta
                                    } else {
                                        CompareDiffLineKind::Context
                                    };
                                    let text = if line.is_empty() {
                                        SharedString::from(" ")
                                    } else {
                                        SharedString::from(format_blame_display_line(line))
                                    };
                                    CompareDiffLine { kind, text }
                                })
                                .collect();
                            let rc = Rc::new(parsed);
                            cache.diff_ptr = ptr;
                            cache.diff_len = len;
                            cache.lines = Rc::clone(&rc);
                            rc
                        }
                    };
                    let line_count = cached_lines.len();
                    uniform_list("compare-diff-lines", line_count, move |range, _, _| {
                        let t = theme();
                        range
                            .filter_map(|idx| {
                                let line = cached_lines.get(idx)?;
                                let (bg, fg) = match line.kind {
                                    CompareDiffLineKind::Hunk => (Some(t.accent_bg), t.link),
                                    CompareDiffLineKind::Add => (Some(t.success_bg), t.success),
                                    CompareDiffLineKind::Del => (Some(t.danger_bg), t.error),
                                    CompareDiffLineKind::Meta => (None, t.subtle),
                                    CompareDiffLineKind::Context => (None, t.text),
                                };
                                Some(
                                    div()
                                        .h(px(18.))
                                        .px(px(6.))
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .when_some(bg, |row, color| row.bg(rgb(color)))
                                        .text_color(rgb(fg))
                                        .child(line.text.clone())
                                        .into_any_element(),
                                )
                            })
                            .collect()
                    })
                    .track_scroll(&dialog.diff_scroll)
                    .size_full()
                    .into_any_element()
                } else {
                    div()
                        .p(px(4.))
                        .text_color(rgb(theme().subtle))
                        .child(tr(
                            "点击左侧文件查看差异",
                            "Select a file on the left to inspect diff",
                        ))
                        .into_any_element()
                };

                let right = div()
                    .flex_1()
                    .min_w_0()
                    .h(body_h)
                    .rounded(px(6.))
                    .bg(rgb(theme().panel))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .p(px(6.))
                    .font_family(crate::ui::history::mono_font())
                    .font_weight(crate::ui::history::code_font_weight())
                    .text_size(crate::ui::history::code_px(11.5))
                    .line_height(crate::ui::history::code_px(18.))
                    .child(right_content);

                div()
                    .flex()
                    .gap(px(8.))
                    .min_w_0()
                    .child(left)
                    .child(right)
                    .into_any_element()
            }
            None if state.compare_loading => div()
                .h(body_h)
                .child(empty(tr("正在比较文件变更…", "Comparing file changes…")))
                .into_any_element(),
            None => div()
                .h(body_h)
                .child(empty(tr(
                    "无法读取比较结果",
                    "Unable to load comparison result",
                )))
                .into_any_element(),
        };

        let selected_compare_file = data.and_then(|d| d.selected_file.clone());
        let fs_target = dialog.target.clone();
        let fs_from = dialog.from_oid.clone();
        let fs_to = dialog.to_oid.clone();
        let fs_from_label = from_short.clone();
        let fs_to_label = to_short.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(dialog_heading(if to_wt {
                        tr(
                            "与工作树对比（Diff with Working Tree）",
                            "Diff with Working Tree",
                        )
                    } else {
                        tr("修订比较（Compare Revisions）", "Compare Revisions")
                    }))
                    .child(pill(
                        from_short,
                        theme().remote_bg,
                        theme().remote_border,
                        theme().remote_text,
                    ))
                    .child(div().text_color(rgb(theme().subtle)).child("→"))
                    .child(pill(
                        to_short,
                        theme().accent_bg,
                        theme().accent_border,
                        theme().link,
                    ))
                    .child(div().flex_1())
                    .when_some(selected_compare_file, |bar, cmp_file| {
                        bar.child(
                            command_button(
                                "compare-revisions-fullscreen",
                                tr("全屏全文对比", "Fullscreen Full-File"),
                                true,
                                true,
                            )
                            .h(px(23.))
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    if to_wt {
                                        view.open_local_compare_tab(
                                            fs_target.clone(),
                                            vec![fs_from.clone()],
                                            cmp_file.clone(),
                                            false,
                                            None,
                                            cx,
                                        );
                                        if let Some(tab_id) = view.custom_tabs.active_id {
                                            view.enter_fullscreen_diff(
                                                super::FullscreenDiffSource::CustomTab(tab_id),
                                                true,
                                                None,
                                                window,
                                                cx,
                                            );
                                        }
                                    } else {
                                        view.open_compare_revisions_fullscreen_tab(
                                            fs_target.clone(),
                                            fs_from.clone(),
                                            fs_to.clone(),
                                            fs_from_label.clone(),
                                            fs_to_label.clone(),
                                            cmp_file.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                },
                            )),
                        )
                    }),
            )
            .child(body)
            .child(
                div().flex().justify_end().child(
                    text_button("close-compare-revisions", tr("关闭", "Close"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ),
                ),
            )
    }

    pub(super) fn open_tags_dialog(
        &mut self,
        target: WorktreeTarget,
        highlight_tag: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_confirmation(
            Dialog::Tags(TagsDialog {
                target: target.clone(),
                highlight_tag,
                selected_remote: None,
                scroll: UniformListScrollHandle::new(),
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(
            RepoOpAction::LoadTags {
                target: target.clone(),
            },
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::LoadRemotes { target }, cx);
    }

    pub(super) fn tags_dialog(
        &self,
        dialog: &TagsDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let writable = self.daily_can_write() && self.active_worktree() == Some(&dialog.target);
        let tags = self
            .workspace
            .repo_ops
            .tags
            .as_ref()
            .filter(|(t, _)| t == &dialog.target)
            .map(|(_, list)| list.as_slice());
        let remotes = self
            .workspace
            .repo_ops
            .remotes
            .as_ref()
            .filter(|(t, _)| t == &dialog.target)
            .map(|(_, list)| list.as_slice())
            .unwrap_or(&[]);
        let active_remote = dialog
            .selected_remote
            .as_deref()
            .filter(|name| remotes.iter().any(|r| r.name == *name))
            .or_else(|| {
                remotes
                    .iter()
                    .find(|r| r.name == "origin")
                    .or_else(|| remotes.first())
                    .map(|r| r.name.as_str())
            })
            .map(ToOwned::to_owned);

        let remote_selector = if remotes.is_empty() {
            div()
                .text_size(px(11.5))
                .text_color(rgb(theme().subtle))
                .child(tr(
                    "未配置远端，无法推送标签（可在 Remotes 中添加）",
                    "No remote configured for pushing tags (add one in Remotes)",
                ))
        } else {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(theme().muted))
                        .child(tr("推送目标远端：", "Push remote:")),
                )
                .children(remotes.iter().enumerate().map(|(idx, r)| {
                    let selected = active_remote.as_deref() == Some(r.name.as_str());
                    let name = r.name.clone();
                    div()
                        .id(("tag-target-remote", idx))
                        .role(Role::Button)
                        .aria_selected(selected)
                        .tab_index(0)
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(if selected {
                            theme().accent_border
                        } else {
                            theme().border
                        }))
                        .bg(rgb(if selected {
                            theme().accent_bg
                        } else {
                            theme().card
                        }))
                        .text_size(px(11.5))
                        .text_color(rgb(if selected { theme().link } else { theme().text }))
                        .hover(|s| {
                            s.bg(rgb(if selected {
                                theme().accent_bg
                            } else {
                                theme().hover
                            }))
                        })
                        .child(r.name.clone())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(Overlay::Dialog(Dialog::Tags(d))) = &mut view.overlay {
                                d.selected_remote = Some(name.clone());
                                cx.notify();
                            }
                        }))
                }))
        };

        let list_view = match tags {
            _ if self.workspace.repo_ops.tags_loading => div()
                .text_color(rgb(theme().subtle))
                .child(tr("正在读取标签列表…", "Loading tags…"))
                .into_any_element(),
            Some(list) if !list.is_empty() => {
                let count = list.len();
                let list_h = (px(54.) * count as f32)
                    .min((viewport_height * 0.45).clamp(px(160.), px(360.)));
                let target_wt = dialog.target.clone();
                let highlight_tag = dialog.highlight_tag.clone();
                let push_remote_opt = active_remote.clone();
                let weak_view = cx.weak_entity();
                uniform_list("tags-list", count, move |range, window, cx| {
                    let Some(entity) = weak_view.upgrade() else {
                        return Vec::new();
                    };
                    let view = entity.read(cx);
                    let Some((_, items)) = view
                        .workspace
                        .repo_ops
                        .tags
                        .as_ref()
                        .filter(|(t, _)| t == &target_wt)
                    else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|idx| {
                            let tag = items.get(idx)?;
                            let highlighted = highlight_tag.as_deref() == Some(tag.name.as_str());
                            let push_target = target_wt.clone();
                            let push_name = tag.name.clone();
                            let push_remote = push_remote_opt.clone();
                            let can_push = writable && push_remote.is_some();
                            let del_target = target_wt.clone();
                            let del_name = tag.name.clone();
                            let short = tag.oid.get(..8).unwrap_or(&tag.oid).to_owned();
                            Some(
                                div()
                                    .h(px(54.))
                                    .pb(px(4.))
                                    .w_full()
                                    .child(
                                        div()
                                            .h(px(50.))
                                            .px(px(10.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(rgb(if highlighted {
                                                theme().warn_border
                                            } else {
                                                theme().border
                                            }))
                                            .bg(rgb(if highlighted {
                                                theme().warn_bg
                                            } else {
                                                theme().card
                                            }))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .flex()
                                                    .flex_col()
                                                    .justify_center()
                                                    .gap(px(2.))
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.))
                                                            .child(pill(
                                                                tag.name.clone(),
                                                                theme().warn_bg,
                                                                theme().warn_border,
                                                                theme().warning,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .text_size(px(11.5))
                                                                    .font_family(crate::ui::history::mono_font())
                                                                    .text_color(rgb(theme().subtle))
                                                                    .child(short),
                                                            ),
                                                    )
                                                    .when(!tag.subject.is_empty(), |col| {
                                                        col.child(
                                                            elide(tag.subject.clone())
                                                                .text_size(px(11.5))
                                                                .text_color(rgb(theme().muted)),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                command_button(
                                                    ("push-tag-row", idx),
                                                    tr("推送", "Push"),
                                                    highlighted,
                                                    can_push,
                                                )
                                                .h(px(24.))
                                                .text_size(px(11.5))
                                                .when(can_push, |btn| {
                                                    btn.on_click(window.listener_for(
                                                        &entity,
                                                        move |view, _, _, cx| {
                                                            if let Some(remote) =
                                                                push_remote.clone()
                                                            {
                                                                view.dispatch_repo_op(
                                                                    RepoOpAction::PushTag {
                                                                        target: push_target.clone(),
                                                                        remote,
                                                                        name: push_name.clone(),
                                                                    },
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ))
                                                }),
                                            )
                                            .child(
                                                danger_button(
                                                    ("delete-tag-row", idx),
                                                    tr("删除…", "Delete…"),
                                                    writable,
                                                )
                                                .h(px(24.))
                                                .text_size(px(11.5))
                                                .when(writable, |btn| {
                                                    btn.on_click(window.listener_for(
                                                        &entity,
                                                        move |view, _, window, cx| {
                                                            view.open_delete_tag_dialog(
                                                                del_target.clone(),
                                                                del_name.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                }),
                                            ),
                                    )
                                    .into_any_element(),
                            )
                        })
                        .collect()
                })
                .track_scroll(&dialog.scroll)
                .h(list_h)
                .w_full()
                .into_any_element()
            }
            _ => div()
                .py(px(16.))
                .text_color(rgb(theme().subtle))
                .child(tr(
                    "当前仓库尚无本地标签（可在提交日志右键某条提交新建标签）",
                    "No local tags yet (right-click a commit in Log to create one)",
                ))
                .into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr(
                "标签管理与推送（Tags）",
                "Manage & Push Tags",
            )))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&dialog.target.root)
                    .display()
                    .to_string(),
            ))
            .child(remote_selector)
            .child(list_view)
            .child(
                div().flex().justify_end().child(
                    text_button("close-tags-dialog", tr("关闭", "Close"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ),
                ),
            )
    }

    pub(super) fn open_settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_global_git_probe(cx);
        self.open_confirmation(Dialog::Settings, window, cx);
    }

    /// 后台异步探测当前全局 Git 版本，避免在设置页 render 热路径阻塞主线程。
    pub(super) fn refresh_global_git_probe(&mut self, cx: &mut Context<Self>) {
        self.git_probe_seq = self.git_probe_seq.wrapping_add(1);
        let seq = self.git_probe_seq;
        self.git_probing = true;
        let raw = self.git_path.clone();
        let (tx, rx) = async_channel::bounded(1);
        let _ = std::thread::Builder::new()
            .name("githalo-git-probe".into())
            .spawn(move || {
                let _ = tx.send_blocking(probe_git_executable(&raw));
            });
        cx.spawn(async move |view, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                if view.git_probe_seq == seq {
                    view.git_probing = false;
                    view.git_probe_cache = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn lookup_repo_git_override(&self, root: &Path) -> Option<(String, String)> {
        let direct = root.to_string_lossy();
        if let Some(val) = self.repo_git_paths.get(direct.as_ref()) {
            return Some((direct.into_owned(), val.clone()));
        }
        if let Ok(canon) = std::fs::canonicalize(root) {
            let canon_str = canon.to_string_lossy();
            if let Some(val) = self.repo_git_paths.get(canon_str.as_ref()) {
                return Some((canon_str.into_owned(), val.clone()));
            }
        }
        None
    }

    fn remove_repo_git_override_keys(&mut self, root: &Path) -> bool {
        let mut removed = self
            .repo_git_paths
            .remove(root.to_string_lossy().as_ref())
            .is_some();
        if let Ok(canon) = std::fs::canonicalize(root)
            && self
                .repo_git_paths
                .remove(canon.to_string_lossy().as_ref())
                .is_some()
        {
            removed = true;
        }
        removed
    }

    fn apply_and_save_git_paths(&mut self, notice: String, cx: &mut Context<Self>) {
        let settings = GitBinarySettings {
            default_git_path: self.git_path.clone(),
            repo_git_paths: self.repo_git_paths.clone(),
        };
        githalo::git_env::apply_settings(&settings);
        self.save_preferences();
        self.refresh_global_git_probe(cx);
        self.notice = Some(notice);
        self.dispatch(Action::Reload, cx);
        cx.notify();
    }

    pub(super) fn remove_repo_git_override(&mut self, root: &Path, cx: &mut Context<Self>) {
        if self.remove_repo_git_override_keys(root) {
            self.apply_and_save_git_paths(
                tr(
                    "已移除项目 Git 覆盖，改用默认 Git",
                    "Removed repository Git override; using default Git",
                )
                .to_owned(),
                cx,
            );
        }
    }

    pub(super) fn clear_global_git_path(&mut self, cx: &mut Context<Self>) {
        if !self.git_path.is_empty() {
            self.git_path.clear();
            self.apply_and_save_git_paths(
                tr(
                    "已恢复使用系统 PATH 中的默认 Git",
                    "Restored default Git from system PATH",
                )
                .to_owned(),
                cx,
            );
        }
    }

    pub(super) fn open_font_picker(
        &mut self,
        target: FontTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut names = cx.text_system().all_font_names();
        names.retain(|name| !name.starts_with('.'));
        names.sort_by_key(|name| name.to_lowercase());
        names.dedup();
        let fonts = Arc::new(names.into_iter().map(SharedString::from).collect());
        let filter =
            cx.new(|cx| TextField::new(tr("搜索字体", "Search fonts"), String::new(), false, cx));
        cx.subscribe(&filter, |_, _, _: &text_field::Changed, cx| cx.notify())
            .detach();
        self.open_confirmation(
            Dialog::FontPicker(FontPickerDialog {
                target,
                filter: filter.clone(),
                fonts,
            }),
            window,
            cx,
        );
        filter.focus_handle(cx).focus(window, cx);
    }

    fn apply_font_choice(
        &mut self,
        target: FontTarget,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            FontTarget::Interface => self.set_ui_font(name, cx),
            FontTarget::Code => self.set_code_font(name, cx),
        }
        self.open_settings_dialog(window, cx);
    }

    pub(super) fn font_picker_dialog(
        &self,
        dialog: &FontPickerDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let target = dialog.target;
        let (title, current) = match target {
            FontTarget::Interface => (tr("界面字体", "Interface Font"), self.ui_font.clone()),
            FontTarget::Code => (tr("代码字体", "Code Font"), self.code_font.clone()),
        };
        let query = dialog.filter.read(cx).text().trim().to_lowercase();
        let matches: Arc<Vec<SharedString>> = Arc::new(
            dialog
                .fonts
                .iter()
                .filter(|name| query.is_empty() || name.to_lowercase().contains(&query))
                .cloned()
                .collect(),
        );
        let count = matches.len();
        let preview = if target == FontTarget::Code {
            "fn main() { 0O1lI }"
        } else {
            "The quick brown fox · 敏捷的狐狸"
        };
        let weak_view = cx.weak_entity();
        let list_current = current.clone();
        let list = uniform_list("font-picker-list", count, move |range, _, _| {
            range
                .filter_map(|idx| {
                    let name = matches.get(idx)?.clone();
                    let selected = name.as_ref() == list_current;
                    let view = weak_view.clone();
                    let chosen = name.to_string();
                    Some(
                        div()
                            .id(("font-picker-row", idx))
                            .h(px(30.))
                            .px(px(10.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(selected, |row| row.bg(rgb(theme().accent_bg)))
                            .hover(|row| row.bg(rgb(theme().hover)))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(12.5))
                                    .font_family(name.clone())
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(px(12.))
                                    .text_color(rgb(theme().muted))
                                    .font_family(name)
                                    .child(preview),
                            )
                            .on_click(move |_, window, cx| {
                                let chosen = chosen.clone();
                                view.update(cx, |view, cx| {
                                    view.apply_font_choice(target, chosen, window, cx)
                                })
                                .ok();
                            }),
                    )
                })
                .collect()
        })
        .h(px(320.));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(title))
            .child(dialog.filter.clone())
            .child(
                div()
                    .border_1()
                    .border_color(rgb(theme().border))
                    .rounded(px(6.))
                    .p(px(4.))
                    .child(if count == 0 {
                        div()
                            .h(px(320.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(theme().muted))
                            .child(tr("没有匹配的字体", "No matching fonts"))
                            .into_any_element()
                    } else {
                        list.into_any_element()
                    }),
            )
            .child(
                div()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        text_button(
                            "font-picker-default",
                            tr("使用默认字体", "Use Default"),
                            current.is_empty(),
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.apply_font_choice(target, String::new(), window, cx);
                            },
                        )),
                    )
                    .child(
                        text_button("font-picker-cancel", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.open_settings_dialog(window, cx)
                            }),
                        ),
                    ),
            )
    }

    pub(super) fn open_git_path_dialog(
        &mut self,
        repo: Option<(Option<WorktreeId>, String, PathBuf)>,
        return_to_settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = match &repo {
            Some((_, _, root)) => self
                .lookup_repo_git_override(root)
                .map(|(_, value)| value)
                .unwrap_or_default(),
            None => self.git_path.clone(),
        };
        let placeholder = if cfg!(windows) {
            tr(
                "输入 Git 安装目录（如 C:\\Program Files\\Git）或 git.exe 路径；留空使用默认",
                "Git install dir (e.g. C:\\Program Files\\Git) or git.exe; empty for default",
            )
        } else {
            tr(
                "输入 Git 安装目录（如 /opt/homebrew）或 git 可执行文件路径；留空使用默认",
                "Git install dir (e.g. /opt/homebrew) or git binary path; empty for default",
            )
        };
        let path_input = cx.new(|cx| TextField::new(placeholder, initial, false, cx));
        cx.subscribe(&path_input, |view, _, _: &text_field::Changed, cx| {
            view.schedule_git_path_dialog_probe(250, cx);
        })
        .detach();
        self.open_confirmation(
            Dialog::GitPathConfig(GitPathConfigDialog {
                repo,
                return_to_settings,
                path_input: path_input.clone(),
                probe_seq: 0,
                probing: false,
                probe_result: None,
                error: None,
            }),
            window,
            cx,
        );
        self.schedule_git_path_dialog_probe(0, cx);
        path_input.focus_handle(cx).focus(window, cx);
    }

    fn schedule_git_path_dialog_probe(&mut self, delay_ms: u64, cx: &mut Context<Self>) {
        let Some(Overlay::Dialog(Dialog::GitPathConfig(dialog))) = &mut self.overlay else {
            return;
        };
        dialog.probe_seq = dialog.probe_seq.wrapping_add(1);
        let seq = dialog.probe_seq;
        dialog.probing = true;
        dialog.error = None;
        let raw = dialog.path_input.read(cx).text().to_owned();
        cx.spawn(async move |view, cx| {
            if delay_ms > 0 {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
            }
            let still_current = view
                .update(cx, |view, _| {
                    matches!(
                        &view.overlay,
                        Some(Overlay::Dialog(Dialog::GitPathConfig(d))) if d.probe_seq == seq
                    )
                })
                .unwrap_or(false);
            if !still_current {
                return;
            }
            let (tx, rx) = async_channel::bounded(1);
            let _ = std::thread::Builder::new()
                .name("githalo-git-dialog-probe".into())
                .spawn(move || {
                    let _ = tx.send_blocking(probe_git_executable(&raw));
                });
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(Overlay::Dialog(Dialog::GitPathConfig(d))) = &mut view.overlay
                    && d.probe_seq == seq
                {
                    d.probing = false;
                    d.probe_result = Some(result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn browse_git_path(&mut self, pick_file: bool, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: pick_file,
            directories: !pick_file,
            multiple: false,
            prompt: Some(
                if pick_file {
                    tr("选择 Git 可执行文件", "Select Git Executable")
                } else {
                    tr("选择 Git 安装目录", "Select Git Installation Directory")
                }
                .into(),
            ),
        });
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(picked) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(Overlay::Dialog(Dialog::GitPathConfig(d))) = &mut view.overlay {
                    let text = picked.to_string_lossy().into_owned();
                    d.path_input
                        .update(cx, |field, cx| field.set_text(text, cx));
                    view.schedule_git_path_dialog_probe(0, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn git_path_config_dialog(
        &self,
        dialog: &GitPathConfigDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let (title, subtitle) = match &dialog.repo {
            Some((_, name, root)) => (
                if is_zh() {
                    format!("配置项目 Git 版本 · {name}")
                } else {
                    format!("Configure Git Version · {name}")
                },
                root.to_string_lossy().into_owned(),
            ),
            None => (
                tr("配置全局默认 Git 目录", "Configure Default Git Path").to_owned(),
                tr(
                    "应用于所有未单独覆盖的项目（留空则使用系统 PATH 中的 git）",
                    "Applies to all repositories without a per-project override (empty uses git from PATH)",
                )
                .to_owned(),
            ),
        };

        let inheritance_hint = dialog.repo.as_ref().and_then(|(_, _, root)| {
            let direct = self.lookup_repo_git_override(root);
            if direct.is_some() {
                return None;
            }
            match effective_override_for(root) {
                Some(eff) if eff.inherited => Some(if is_zh() {
                    format!(
                        "当前未单独设置，正继承父目录（{}）的配置：{}",
                        eff.matched_repo_root, eff.configured_git_path
                    )
                } else {
                    format!(
                        "Inheriting parent override ({}): {}",
                        eff.matched_repo_root, eff.configured_git_path
                    )
                }),
                _ => Some(if !self.git_path.trim().is_empty() {
                    if is_zh() {
                        format!("当前跟随全局默认 Git：{}", self.git_path)
                    } else {
                        format!("Following global Git: {}", self.git_path)
                    }
                } else {
                    tr(
                        "当前跟随全局默认（系统 PATH 中的 git）",
                        "Following global default (git from system PATH)",
                    )
                    .to_owned()
                }),
            }
        });

        let probe_banner = if dialog.probing {
            div()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(6.))
                .bg(rgb(theme().sidebar_bg))
                .border_1()
                .border_color(rgb(theme().border))
                .text_size(px(11.5))
                .text_color(rgb(theme().muted))
                .child(tr("正在检测 Git 版本…", "Probing Git executable…"))
        } else if let Some(result) = &dialog.probe_result {
            match result {
                Ok(info) => div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(theme().brand_bg))
                    .border_1()
                    .border_color(rgb(theme().brand_border))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme().brand_text))
                            .child(if info.is_system_default {
                                if is_zh() {
                                    format!("已检测到系统默认：{}", info.version_line)
                                } else {
                                    format!("System default: {}", info.version_line)
                                }
                            } else {
                                info.version_line.clone()
                            }),
                    )
                    .child(
                        div()
                            .font_family(mono_font())
                            .text_size(px(10.5))
                            .text_color(rgb(theme().muted))
                            .child(info.executable.to_string_lossy().into_owned()),
                    ),
                Err(err) => div()
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(rgb(theme().danger_bg))
                    .border_1()
                    .border_color(rgb(theme().danger_border))
                    .text_size(px(11.5))
                    .text_color(rgb(theme().error))
                    .child(err.clone()),
            }
        } else {
            div()
        };

        let return_to_settings = dialog.return_to_settings;
        let has_initial_override = match &dialog.repo {
            Some((_, _, root)) => self.lookup_repo_git_override(root).is_some(),
            None => !self.git_path.trim().is_empty(),
        };

        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(
                cx.listener(|view, _: &Confirm, window, cx| {
                    view.submit_git_path_config(window, cx)
                }),
            )
            .child(dialog_heading(title))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(theme().subtle))
                    .child(subtitle),
            )
            .when_some(inheritance_hint, |col, hint| {
                col.child(
                    div()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(6.))
                        .bg(rgb(theme().sidebar_bg))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .text_size(px(11.5))
                        .text_color(rgb(theme().muted))
                        .child(hint),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr(
                                "Git 目录或可执行文件路径",
                                "Git directory or executable path",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                text_button(
                                    "git-path-browse-dir",
                                    tr("选择目录…", "Folder…"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.browse_git_path(false, cx);
                                    },
                                )),
                            )
                            .child(
                                text_button(
                                    "git-path-browse-file",
                                    tr("选择文件…", "File…"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.browse_git_path(true, cx);
                                    },
                                )),
                            ),
                    ),
            )
            .child(dialog.path_input.clone())
            .child(probe_banner)
            .children(
                dialog
                    .error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(
                div()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().when(has_initial_override, |wrap| {
                        wrap.child(
                            text_button(
                                "git-path-reset-default",
                                if dialog.repo.is_some() {
                                    tr("取消项目覆盖", "Use Global Default")
                                } else {
                                    tr("恢复系统默认", "Use System PATH")
                                },
                                false,
                            )
                            .on_click(cx.listener(
                                |view, _, window, cx| view.reset_git_path_dialog(window, cx),
                            )),
                        )
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                text_button("cancel-git-path", tr("取消", "Cancel"), false)
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        if return_to_settings {
                                            view.open_settings_dialog(window, cx);
                                        } else {
                                            view.close_overlay(window, cx);
                                        }
                                    })),
                            )
                            .child(
                                text_button("save-git-path", tr("保存", "Save"), true).on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.submit_git_path_config(window, cx);
                                    }),
                                ),
                            ),
                    ),
            )
    }

    fn reset_git_path_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Dialog(Dialog::GitPathConfig(dialog))) = &self.overlay else {
            return;
        };
        let repo = dialog.repo.clone();
        let return_to_settings = dialog.return_to_settings;
        match repo {
            Some((_, _, root)) => self.remove_repo_git_override(&root, cx),
            None => self.clear_global_git_path(cx),
        }
        if return_to_settings {
            self.open_settings_dialog(window, cx);
        } else {
            self.close_overlay(window, cx);
        }
    }

    fn submit_git_path_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Dialog(Dialog::GitPathConfig(dialog))) = &self.overlay else {
            return;
        };
        let raw = dialog.path_input.read(cx).text().trim().to_owned();
        let repo = dialog.repo.clone();
        let return_to_settings = dialog.return_to_settings;
        let probe_err = match &dialog.probe_result {
            Some(Err(err)) if !dialog.probing => Some(err.clone()),
            _ => None,
        };
        if !raw.is_empty() {
            if let Err(err) = resolve_git_executable(&raw) {
                if let Some(Overlay::Dialog(Dialog::GitPathConfig(d))) = &mut self.overlay {
                    d.error = Some(err.into());
                    cx.notify();
                }
                return;
            }
            if let Some(err) = probe_err {
                if let Some(Overlay::Dialog(Dialog::GitPathConfig(d))) = &mut self.overlay {
                    d.error = Some(err.into());
                    cx.notify();
                }
                return;
            }
        }

        let notice = match repo {
            Some((_, name, root)) => {
                self.remove_repo_git_override_keys(&root);
                if raw.is_empty() {
                    if is_zh() {
                        format!("已移除「{name}」的独立 Git 配置，改用默认 Git")
                    } else {
                        format!("Cleared custom Git path for {name}")
                    }
                } else {
                    self.repo_git_paths
                        .insert(root.to_string_lossy().into_owned(), raw);
                    if is_zh() {
                        format!("已为「{name}」更新 Git 路径")
                    } else {
                        format!("Updated Git path for {name}")
                    }
                }
            }
            None => {
                self.git_path = raw.clone();
                if raw.is_empty() {
                    tr(
                        "已恢复使用系统 PATH 中的默认 Git",
                        "Restored default Git from system PATH",
                    )
                    .to_owned()
                } else {
                    tr("已更新全局默认 Git 路径", "Updated default Git path").to_owned()
                }
            }
        };
        self.apply_and_save_git_paths(notice, cx);
        if return_to_settings {
            self.open_settings_dialog(window, cx);
        } else {
            self.close_overlay(window, cx);
        }
    }

    pub(super) fn settings_dialog(&self, cx: &mut Context<Self>) -> Div {
        let active_section = self.settings_section;
        let nav_items = [
            (
                SettingsSection::Appearance,
                Icon::Eye,
                tr("外观与语言", "Appearance & language"),
            ),
            (
                SettingsSection::General,
                Icon::Branch,
                tr("Git 设置", "Git"),
            ),
            (
                SettingsSection::Workspace,
                Icon::PanelLeft,
                tr("工作区布局", "Workspace"),
            ),
            (
                SettingsSection::Updates,
                Icon::Download,
                tr("更新", "Updates"),
            ),
            (
                SettingsSection::Shortcuts,
                Icon::Target,
                tr("快捷键", "Shortcuts"),
            ),
        ];

        let (page_title, page_subtitle) = match active_section {
            SettingsSection::Appearance => (
                tr("外观与语言", "Appearance & language"),
                tr(
                    "选择主题、缩放比例与显示语言",
                    "Choose a theme, interface scale and display language",
                ),
            ),
            SettingsSection::General => (
                tr("Git 设置", "Git Settings"),
                tr(
                    "配置拉取策略、自动获取远端更新及 Git 安装目录",
                    "Configure pull strategy, automatic fetch, and Git executables",
                ),
            ),
            SettingsSection::Updates => (
                tr("软件更新", "Software updates"),
                tr("当前版本与自动检查", "Current version and automatic checks"),
            ),
            SettingsSection::Workspace => (
                tr("工作区与面板布局", "Workspace & Layout"),
                tr(
                    "自定义侧边栏分支抽屉、日志分栏及默认差异对比方式",
                    "Customize branch panels, commit details, and default diff layout",
                ),
            ),
            SettingsSection::Shortcuts => (
                tr("键盘快捷键", "Keyboard Shortcuts"),
                tr(
                    "常用导航、Git 操作与编辑快捷键速查",
                    "Quick reference for navigation, Git actions, and editor shortcuts",
                ),
            ),
        };

        let left_rail = div()
            .w(px(188.))
            .flex_shrink_0()
            .h_full()
            .rounded_l(px(11.))
            .bg(rgb(theme().sidebar_bg))
            .border_r_1()
            .border_color(rgb(theme().border))
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(14.))
                    .pt(px(15.))
                    .pb(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(
                        div()
                            .size(px(28.))
                            .rounded(px(7.))
                            .bg(rgb(theme().brand_bg))
                            .border_1()
                            .border_color(rgb(theme().brand_border))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(Icon::Settings, theme().brand)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme().text))
                                    .child(tr("偏好设置", "Preferences")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(theme().subtle))
                                    .child("GitHalo"),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .px(px(8.))
                    .py(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(nav_items.into_iter().enumerate().map(
                        |(idx, (section, ico, label))| {
                            let selected = active_section == section;
                            div()
                                .id(("settings-nav", idx))
                                .role(Role::Tab)
                                .aria_label(label)
                                .aria_selected(selected)
                                .tab_index(0)
                                .relative()
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .bg(rgb(if selected {
                                    theme().active
                                } else {
                                    theme().sidebar_bg
                                }))
                                .text_size(px(12.5))
                                .text_color(rgb(if selected {
                                    theme().text
                                } else {
                                    theme().muted
                                }))
                                .when(selected, |item| {
                                    item.font_weight(FontWeight::MEDIUM).child(selection_bar())
                                })
                                .hover(move |s| {
                                    s.bg(rgb(if selected {
                                        theme().active
                                    } else {
                                        theme().hover
                                    }))
                                    .text_color(rgb(theme().text))
                                })
                                .child(icon(
                                    ico,
                                    if selected {
                                        theme().brand
                                    } else {
                                        theme().muted
                                    },
                                ))
                                .child(elide(label))
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.settings_section = section;
                                    if section == SettingsSection::General
                                        && view.git_probe_cache.is_none()
                                        && !view.git_probing
                                    {
                                        view.refresh_global_git_probe(cx);
                                    }
                                    cx.notify();
                                }))
                        },
                    )),
            )
            .child(
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(rgb(theme().border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(crate::ui::history::mono_font())
                            .text_size(px(10.5))
                            .text_color(rgb(theme().subtle))
                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                    )
                    .child(
                        div()
                            .id("settings-open-about")
                            .role(Role::Button)
                            .tab_index(0)
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .text_size(px(11.))
                            .text_color(rgb(theme().muted))
                            .hover(|s| s.bg(rgb(theme().hover)).text_color(rgb(theme().text)))
                            .child(tr("关于", "About"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_confirmation(Dialog::About, window, cx);
                            })),
                    ),
            );

        let body_content: AnyElement = match active_section {
            SettingsSection::Appearance => self.settings_appearance_pane(cx).into_any_element(),
            SettingsSection::General => self.settings_general_pane(cx).into_any_element(),
            SettingsSection::Updates => self.settings_updates_pane(cx).into_any_element(),
            SettingsSection::Workspace => self.settings_workspace_pane(cx).into_any_element(),
            SettingsSection::Shortcuts => self.settings_shortcuts_pane().into_any_element(),
        };

        let right_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded_r(px(11.))
            .bg(rgb(theme().panel))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(56.))
                    .flex_shrink_0()
                    .px(px(22.))
                    .border_b_1()
                    .border_color(rgb(theme().border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme().text))
                                    .child(page_title),
                            )
                            .child(
                                elide(page_subtitle)
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().subtle)),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-close-x")
                            .role(Role::Button)
                            .aria_label(tr("关闭设置", "Close Settings"))
                            .tab_index(0)
                            .size(px(26.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(|s| s.bg(rgb(theme().hover)))
                            .child(icon(Icon::Close, theme().muted))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_overlay(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(22.))
                    .py(px(18.))
                    .child(body_content),
            )
            .child(
                div()
                    .h(px(44.))
                    .flex_shrink_0()
                    .px(px(22.))
                    .rounded_br(px(11.))
                    .bg(rgb(theme().sidebar_bg))
                    .border_t_1()
                    .border_color(rgb(theme().border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(div().size(px(6.)).rounded(px(999.)).bg(rgb(theme().brand)))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme().subtle))
                                    .child(tr(
                                        "所有更改实时生效并自动保存",
                                        "All changes apply immediately and save automatically",
                                    )),
                            ),
                    )
                    .child(
                        text_button("close-settings-dialog", tr("完成", "Done"), true).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    ),
            );

        div()
            .flex()
            .w_full()
            .h_full()
            .min_h_0()
            .child(left_rail)
            .child(right_pane)
    }

    fn settings_appearance_pane(&self, cx: &mut Context<Self>) -> Div {
        let row = |name: &'static str, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .py(px(15.))
                .border_b_1()
                .border_color(rgb(theme().border))
                .child(div().font_weight(FontWeight::MEDIUM).child(name))
                .child(control)
        };
        let themes = [
            (ThemePreference::System, tr("跟随系统", "System")),
            (ThemePreference::Light, tr("浅色", "Light")),
            (ThemePreference::Dark, tr("深色", "Dark")),
        ];
        let langs = [
            (LanguagePreference::System, tr("跟随系统", "System")),
            (LanguagePreference::ZhCn, "简体中文"),
            (LanguagePreference::EnUs, "English"),
        ];
        let choices = || {
            div()
                .flex()
                .items_center()
                .gap(px(3.))
                .rounded(px(6.))
                .bg(rgb(theme().sidebar_bg))
                .p(px(3.))
        };
        div()
            .flex()
            .flex_col()
            .child(row(
                tr("主题", "Theme"),
                choices()
                    .children(themes.into_iter().enumerate().map(|(i, (value, label))| {
                        text_button(("settings-theme", i), label, self.theme_pref == value)
                            .aria_selected(self.theme_pref == value)
                            .on_click(cx.listener(move |v, _, w, cx| v.set_theme(value, w, cx)))
                    }))
                    .into_any_element(),
            ))
            .child(row(
                tr("界面缩放", "Interface scale"),
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        command_button("settings-zoom-out", "−", false, self.ui_scale > 90)
                            .aria_label(tr("缩小界面", "Zoom out"))
                            .when(self.ui_scale > 90, |b| {
                                b.on_click(cx.listener(|v, _, w, cx| v.step_ui_scale(-5, w, cx)))
                            }),
                    )
                    .child(
                        text_button("settings-zoom-reset", format!("{}%", self.ui_scale), false)
                            .aria_label(tr("重置为 100%", "Reset to 100%"))
                            .tooltip(tooltip(tr("重置为 100%", "Reset to 100%").to_owned()))
                            .on_click(cx.listener(|v, _, w, cx| v.set_ui_scale(100, w, cx))),
                    )
                    .child(
                        command_button("settings-zoom-in", "+", false, self.ui_scale < 130)
                            .aria_label(tr("放大界面", "Zoom in"))
                            .when(self.ui_scale < 130, |b| {
                                b.on_click(cx.listener(|v, _, w, cx| v.step_ui_scale(5, w, cx)))
                            }),
                    )
                    .into_any_element(),
            ))
            .child(row(
                tr("显示语言", "Display language"),
                choices()
                    .children(langs.into_iter().enumerate().map(|(i, (value, label))| {
                        text_button(("settings-lang", i), label, self.language_pref == value)
                            .aria_selected(self.language_pref == value)
                            .on_click(cx.listener(move |v, _, _, cx| v.set_language(value, cx)))
                    }))
                    .into_any_element(),
            ))
            .child(row(
                tr("界面字体", "Interface font"),
                self.font_setting_control(FontTarget::Interface, cx),
            ))
            .child(row(
                tr("界面字重", "Interface weight"),
                self.font_weight_control(FontTarget::Interface, cx),
            ))
            .child(row(
                tr("代码字体", "Code font"),
                self.font_setting_control(FontTarget::Code, cx),
            ))
            .child(row(tr("代码字号", "Code size"), self.code_size_control(cx)))
            .child(row(
                tr("代码字重", "Code weight"),
                self.font_weight_control(FontTarget::Code, cx),
            ))
    }

    /// Weight choices for the interface or code font.
    fn font_weight_control(&self, target: FontTarget, cx: &mut Context<Self>) -> AnyElement {
        let weights = [
            (300u16, tr("细", "Light")),
            (400, tr("常规", "Regular")),
            (500, tr("中等", "Medium")),
            (600, tr("半粗", "Semibold")),
            (700, tr("粗", "Bold")),
        ];
        let (id, current) = match target {
            FontTarget::Interface => ("settings-ui-weight", self.ui_font_weight),
            FontTarget::Code => ("settings-code-weight", self.code_font_weight),
        };
        div()
            .flex()
            .items_center()
            .gap(px(3.))
            .rounded(px(6.))
            .bg(rgb(theme().sidebar_bg))
            .p(px(3.))
            .children(weights.into_iter().enumerate().map(|(i, (weight, label))| {
                text_button((id, i), label, current == weight)
                    .aria_selected(current == weight)
                    .font_weight(FontWeight(weight as f32))
                    .on_click(cx.listener(move |v, _, _, cx| match target {
                        FontTarget::Interface => v.set_ui_font_weight(weight, cx),
                        FontTarget::Code => v.set_code_font_metrics(v.code_font_scale, weight, cx),
                    }))
            }))
            .into_any_element()
    }

    /// −/percent/+ stepper for code text size; the percent button resets to 100%.
    fn code_size_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let scale = self.code_font_scale;
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(
                command_button("settings-code-size-down", "−", false, scale > 70)
                    .aria_label(tr("减小代码字号", "Smaller code text"))
                    .when(scale > 70, |b| {
                        b.on_click(cx.listener(move |v, _, _, cx| {
                            v.set_code_font_metrics(scale.saturating_sub(5), v.code_font_weight, cx)
                        }))
                    }),
            )
            .child(
                text_button("settings-code-size-reset", format!("{scale}%"), false)
                    .aria_label(tr("重置为 100%", "Reset to 100%"))
                    .tooltip(tooltip(tr("重置为 100%", "Reset to 100%").to_owned()))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.set_code_font_metrics(100, v.code_font_weight, cx)
                    })),
            )
            .child(
                command_button("settings-code-size-up", "+", false, scale < 200)
                    .aria_label(tr("增大代码字号", "Larger code text"))
                    .when(scale < 200, |b| {
                        b.on_click(cx.listener(move |v, _, _, cx| {
                            v.set_code_font_metrics(scale + 5, v.code_font_weight, cx)
                        }))
                    }),
            )
            .into_any_element()
    }

    /// Settings control for one font: the current font (shown in that font) opens the picker.
    fn font_setting_control(&self, target: FontTarget, cx: &mut Context<Self>) -> AnyElement {
        let (id, current, default_name) = match target {
            FontTarget::Interface => (
                "settings-ui-font",
                self.ui_font.clone(),
                tr("系统默认", "System default").to_owned(),
            ),
            FontTarget::Code => (
                "settings-code-font",
                self.code_font.clone(),
                format!(
                    "{} ({})",
                    super::history::default_mono_font(),
                    tr("默认", "default")
                ),
            ),
        };
        let label = if current.is_empty() {
            default_name
        } else {
            current.clone()
        };
        let mut button = text_button(id, format!("{label} …"), false)
            .tooltip(tooltip(tr("选择字体", "Choose font").to_owned()))
            .on_click(cx.listener(move |v, _, w, cx| v.open_font_picker(target, w, cx)));
        if target == FontTarget::Code {
            button = button.font_family(super::history::mono_font());
        } else if !current.is_empty() {
            button = button.font_family(SharedString::from(current));
        }
        button.into_any_element()
    }

    fn settings_general_pane(&self, cx: &mut Context<Self>) -> Div {
        let strategies = [
            (
                PullStrategy::FastForwardOnly,
                Some(tr("推荐", "Recommended")),
            ),
            (PullStrategy::Merge, None),
            (PullStrategy::Rebase, None),
        ];

        let auto_fetch_enabled = self.auto_fetch_interval != AutoFetchInterval::Off;
        let scopes = [
            (AutoFetchScope::ActiveRepo, Some(tr("推荐", "Recommended"))),
            (AutoFetchScope::ActiveAndVisibleTopLevel, None),
        ];

        div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(settings_section_label(tr(
                        "默认 PULL 更新策略",
                        "DEFAULT PULL STRATEGY",
                    )))
                    .child(
                        settings_card().children(strategies.into_iter().enumerate().map(
                            |(idx, (strategy, badge))| {
                                let selected = self.default_pull_strategy == strategy;
                                div()
                                    .id(("settings-pull-strategy", idx))
                                    .role(Role::Button)
                                    .aria_selected(selected)
                                    .tab_index(0)
                                    .when(idx == 0, |row| row.rounded_t(px(7.)))
                                    .when(idx + 1 == strategies.len(), |row| row.rounded_b(px(7.)))
                                    .when(idx > 0, |row| {
                                        row.border_t_1().border_color(rgb(theme().border))
                                    })
                                    .px(px(14.))
                                    .py(px(11.))
                                    .bg(rgb(if selected {
                                        theme().brand_bg
                                    } else {
                                        theme().card
                                    }))
                                    .hover(move |s| {
                                        s.bg(rgb(if selected {
                                            theme().brand_bg
                                        } else {
                                            theme().hover
                                        }))
                                    })
                                    .flex()
                                    .items_start()
                                    .gap(px(10.))
                                    .child(div().pt(px(2.)).child(radio_dot(selected)))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(if selected {
                                                                FontWeight::SEMIBOLD
                                                            } else {
                                                                FontWeight::MEDIUM
                                                            })
                                                            .text_color(rgb(if selected {
                                                                theme().brand_text
                                                            } else {
                                                                theme().text
                                                            }))
                                                            .child(strategy.label()),
                                                    )
                                                    .when_some(badge, |row, text| {
                                                        row.child(pill(
                                                            text,
                                                            theme().panel,
                                                            theme().brand_border,
                                                            theme().brand_text,
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .line_height(px(16.))
                                                    .text_color(rgb(theme().subtle))
                                                    .child(strategy.description()),
                                            ),
                                    )
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.default_pull_strategy = strategy;
                                        view.save_preferences();
                                        cx.notify();
                                    }))
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(settings_section_label(tr(
                        "自动获取远端更新",
                        "AUTOMATIC FETCH",
                    )))
                    .child(
                        settings_card()
                            .child(
                                div()
                                    .px(px(14.))
                                    .py(px(11.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(10.))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(theme().text))
                                                    .child(tr("检查频率", "Fetch Interval")),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(3.))
                                                    .rounded(px(6.))
                                                    .bg(rgb(theme().sidebar_bg))
                                                    .p(px(3.))
                                                    .children(
                                                        AUTO_FETCH_INTERVALS
                                                            .into_iter()
                                                            .enumerate()
                                                            .map(|(i, interval)| {
                                                                let active =
                                                                    self.auto_fetch_interval == interval;
                                                                text_button(
                                                                    ("settings-auto-fetch-interval", i),
                                                                    interval.label(),
                                                                    active,
                                                                )
                                                                .aria_selected(active)
                                                                .on_click(cx.listener(
                                                                    move |view, _, _, cx| {
                                                                        view.set_auto_fetch_interval(
                                                                            interval, cx,
                                                                        );
                                                                    },
                                                                ))
                                                            }),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .line_height(px(16.))
                                            .text_color(rgb(theme().subtle))
                                            .child(tr(
                                                "窗口位于前台时在后台静默同步远端更新；断网自动退避，切仓或切回窗口时按需补刷",
                                                "Silently fetches remote updates while active; backs off automatically offline and catches up on repository switch or window focus",
                                            )),
                                    ),
                            )
                            .children(scopes.into_iter().enumerate().map(|(idx, (scope, badge))| {
                                let selected = self.auto_fetch_scope == scope;
                                div()
                                    .id(("settings-auto-fetch-scope", idx))
                                    .role(Role::Button)
                                    .aria_selected(selected && auto_fetch_enabled)
                                    .when(auto_fetch_enabled, |row| row.tab_index(0))
                                    .when(idx + 1 == scopes.len(), |row| row.rounded_b(px(7.)))
                                    .border_t_1()
                                    .border_color(rgb(theme().border))
                                    .px(px(14.))
                                    .py(px(11.))
                                    .when(!auto_fetch_enabled, |row| row.opacity(0.45))
                                    .bg(rgb(if selected && auto_fetch_enabled {
                                        theme().brand_bg
                                    } else {
                                        theme().card
                                    }))
                                    .when(auto_fetch_enabled, |row| {
                                        row.hover(move |s| {
                                            s.bg(rgb(if selected {
                                                theme().brand_bg
                                            } else {
                                                theme().hover
                                            }))
                                        })
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.set_auto_fetch_scope(scope, cx);
                                        }))
                                    })
                                    .flex()
                                    .items_start()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .pt(px(2.))
                                            .child(radio_dot(selected && auto_fetch_enabled)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(if selected && auto_fetch_enabled {
                                                                FontWeight::SEMIBOLD
                                                            } else {
                                                                FontWeight::MEDIUM
                                                            })
                                                            .text_color(rgb(if selected && auto_fetch_enabled {
                                                                theme().brand_text
                                                            } else {
                                                                theme().text
                                                            }))
                                                            .child(scope.label()),
                                                    )
                                                    .when_some(badge, |row, text| {
                                                        row.child(pill(
                                                            text,
                                                            theme().panel,
                                                            theme().brand_border,
                                                            theme().brand_text,
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .line_height(px(16.))
                                                    .text_color(rgb(theme().subtle))
                                                    .child(scope.description()),
                                            ),
                                    )
                            })),
                    ),
            )
            .child(self.settings_git_paths_section(cx))
            .when(cfg!(target_os = "macos"), |pane| {
                pane.child(self.settings_cli_section(cx))
            })
    }

    #[cfg(not(target_os = "macos"))]
    fn settings_cli_section(&self, _cx: &mut Context<Self>) -> Div {
        div()
    }

    #[cfg(target_os = "macos")]
    fn settings_cli_section(&self, cx: &mut Context<Self>) -> Div {
        use super::cli_install::{CLI_TARGET, cli_install_state, install_cli};
        let target = Path::new(CLI_TARGET);
        let state = cli_install_state(target);
        let (status, status_color) = match (&self.cli_install_result, state) {
            (_, _) if self.cli_installing => {
                (tr("正在安装…", "Installing…").to_owned(), theme().muted)
            }
            (Some(Err(err)), _) => (err.clone(), theme().error),
            (_, Some(true)) => (
                format!("{} {CLI_TARGET}", tr("已安装到", "Installed at")),
                theme().muted,
            ),
            (_, Some(false)) => (
                format!(
                    "{CLI_TARGET} {}",
                    tr("已被其他程序占用", "is used by another program")
                ),
                theme().error,
            ),
            (_, None) => (tr("未安装", "Not installed").to_owned(), theme().muted),
        };
        let label = if state == Some(true) {
            tr("重新安装", "Reinstall")
        } else {
            tr("安装命令", "Install Command")
        };
        let enabled = !self.cli_installing && state != Some(false);
        let card = settings_card().child(
            div()
                .px(px(14.))
                .py(px(11.))
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme().text))
                                .child(tr(
                                    "在终端中输入 githalo 打开当前仓库",
                                    "Type githalo in a terminal to open the current repository",
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(status_color))
                                .child(status),
                        ),
                )
                .child(
                    command_button("settings-install-cli", label, false, enabled)
                        .flex_shrink_0()
                        .when(enabled, |b| {
                            b.on_click(cx.listener(|view, _, _, cx| {
                                view.cli_installing = true;
                                view.cli_install_result = None;
                                cx.notify();
                                let task = cx
                                    .background_executor()
                                    .spawn(async { install_cli(Path::new(CLI_TARGET)) });
                                cx.spawn(async move |view, cx| {
                                    let result = task.await;
                                    let _ = view.update(cx, |view, cx| {
                                        view.cli_installing = false;
                                        view.cli_install_result =
                                            Some(result.map(|p| p.display().to_string()));
                                        cx.notify();
                                    });
                                })
                                .detach();
                            }))
                        }),
                ),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(settings_section_label(tr("命令行工具", "COMMAND LINE")))
            .child(card)
    }

    fn settings_git_paths_section(&self, cx: &mut Context<Self>) -> Div {
        let has_global_custom = !self.git_path.trim().is_empty();
        let global_path_label = if has_global_custom {
            self.git_path.clone()
        } else {
            tr("跟随系统 PATH 中的 git", "System default (git from PATH)").to_owned()
        };
        let global_version_chip = if self.git_probing {
            Some((
                tr("检测中…", "Probing…").to_owned(),
                theme().sidebar_bg,
                theme().border,
                theme().subtle,
            ))
        } else {
            match &self.git_probe_cache {
                Some(Ok(info)) => Some((
                    info.version_line.clone(),
                    theme().brand_bg,
                    theme().brand_border,
                    theme().brand_text,
                )),
                Some(Err(_)) => Some((
                    tr("路径不可用", "Unavailable").to_owned(),
                    theme().danger_bg,
                    theme().danger_border,
                    theme().error,
                )),
                None => None,
            }
        };

        let mut override_rows = Vec::new();
        for (repo_root, git_path) in &self.repo_git_paths {
            let matched_repo = self
                .workspace
                .repos
                .iter()
                .find(|r| r.target.root.to_string_lossy() == repo_root.as_str());
            let repo_id = matched_repo.map(|r| r.target.id);
            let display_name = matched_repo
                .map(|r| r.name.clone())
                .or_else(|| {
                    Path::new(repo_root)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| repo_root.clone());
            override_rows.push((
                repo_id,
                display_name,
                PathBuf::from(repo_root),
                repo_root.clone(),
                git_path.clone(),
            ));
        }

        let active_repo = self
            .workspace
            .selected
            .and_then(|id| self.workspace.repo(id))
            .map(|r| (r.target.id, r.name.clone(), r.target.root.clone()));

        let mut card = settings_card().child(
            div()
                .px(px(14.))
                .py(px(11.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(7.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(theme().text))
                                        .child(tr("全局默认 Git", "Default Git Executable")),
                                )
                                .when_some(global_version_chip, |row, (text, bg, border, fg)| {
                                    row.child(pill(text, bg, border, fg))
                                }),
                        )
                        .child(
                            elide(global_path_label)
                                .when(has_global_custom, |el| el.font_family(mono_font()))
                                .text_size(px(11.5))
                                .text_color(rgb(theme().subtle)),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when(has_global_custom, |row| {
                            row.child(
                                text_button(
                                    "settings-clear-global-git",
                                    tr("恢复默认", "Reset"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.clear_global_git_path(cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            text_button(
                                "settings-edit-global-git",
                                tr("配置…", "Configure…"),
                                false,
                            )
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.open_git_path_dialog(None, true, window, cx);
                                },
                            )),
                        ),
                ),
        );

        for (idx, (repo_id, name, root_path, root_str, git_path)) in
            override_rows.into_iter().enumerate()
        {
            let edit_root = root_path.clone();
            let edit_name = name.clone();
            let remove_root = root_path;
            card = card.child(
                div()
                    .border_t_1()
                    .border_color(rgb(theme().border))
                    .px(px(14.))
                    .py(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(theme().text))
                                            .child(name),
                                    )
                                    .child(
                                        elide(git_path)
                                            .flex_1()
                                            .font_family(mono_font())
                                            .text_size(px(11.))
                                            .text_color(rgb(theme().brand_text)),
                                    ),
                            )
                            .child(
                                elide(root_str)
                                    .text_size(px(11.))
                                    .text_color(rgb(theme().subtle)),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(
                                text_button(
                                    ("settings-edit-repo-git", idx),
                                    tr("编辑", "Edit"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.open_git_path_dialog(
                                            Some((repo_id, edit_name.clone(), edit_root.clone())),
                                            true,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                text_button(
                                    ("settings-remove-repo-git", idx),
                                    tr("移除", "Remove"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        view.remove_repo_git_override(&remove_root, cx);
                                    },
                                )),
                            ),
                    ),
            );
        }

        card = card.child(
            div()
                .border_t_1()
                .border_color(rgb(theme().border))
                .px(px(14.))
                .py(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(rgb(theme().subtle))
                        .child(tr(
                            "也可在左侧仓库列表右键任意项目单独指定 Git 版本（子仓库自动继承父仓配置）",
                            "Or right-click any repository in the sidebar to assign a project-specific Git (sub-repos inherit parent overrides)",
                        )),
                )
                .when_some(active_repo, |row, (id, name, root)| {
                    let has_override = self.lookup_repo_git_override(&root).is_some();
                    let btn_label = if has_override {
                        tr("配置当前仓库…", "Current Repo…").to_owned()
                    } else if is_zh() {
                        format!("为「{name}」配置…")
                    } else {
                        format!("Set for {name}…")
                    };
                    row.child(
                        text_button("settings-configure-active-repo-git", btn_label, false)
                            .flex_shrink_0()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.open_git_path_dialog(
                                    Some((Some(id), name.clone(), root.clone())),
                                    true,
                                    window,
                                    cx,
                                );
                            })),
                    )
                }),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(settings_section_label(tr("Git 安装目录", "GIT EXECUTABLE")))
            .child(card)
    }

    fn settings_updates_pane(&self, cx: &mut Context<Self>) -> Div {
        div().flex().flex_col()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(settings_section_label(tr("软件更新", "SOFTWARE UPDATE")))
                    .child(
                        settings_card()
                            .child(settings_toggle_row(
                                "settings-toggle-auto-updates",
                                tr("自动检查新版本", "Automatically Check for Updates"),
                                tr(
                                    "启动后在后台静默检查可用更新，发现新版本时在顶栏轻提示",
                                    "Silently check for available updates in the background on launch",
                                ),
                                None,
                                self.auto_check_updates,
                                false,
                                cx.listener(|view, _, _, cx| {
                                    view.auto_check_updates = !view.auto_check_updates;
                                    view.save_preferences();
                                    cx.notify();
                                }),
                            )
                            .rounded_t(px(7.)))
                            .child(
                                div()
                                    .border_t_1()
                                    .border_color(rgb(theme().border))
                                    .px(px(14.))
                                    .py(px(11.))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(theme().text))
                                                    .child(format!(
                                                        "{} v{}",
                                                        tr("当前版本", "Current Version"),
                                                        env!("CARGO_PKG_VERSION")
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(rgb(theme().subtle))
                                                    .child(tr(
                                                        "支持应用内下载、校验并一键重启更新",
                                                        "Download, verify, and restart to update in-app",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        text_button(
                                            "settings-check-updates-now",
                                            tr("检查更新…", "Check Now…"),
                                            false,
                                        )
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.open_update_dialog(window, cx);
                                        })),
                                    ),
                            ),
                    ),
            )
    }

    fn settings_workspace_pane(&self, cx: &mut Context<Self>) -> Div {
        let mod_key = if cfg!(target_os = "macos") {
            "⌘B"
        } else {
            "Ctrl+B"
        };
        let show_details = self.show_commit_details;

        div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(settings_section_label(tr(
                        "面板与提交日志",
                        "PANELS & COMMIT LOG",
                    )))
                    .child(
                        settings_card()
                            .child(settings_toggle_row(
                                "settings-toggle-branches-drawer",
                                tr("侧边栏分支与标签抽屉", "Sidebar Branches & Tags Drawer"),
                                tr(
                                    "在仓库列表底部显示可拖拽高度的紧凑分支树",
                                    "Show a resizable compact branch tree below repositories",
                                ),
                                None,
                                self.show_branches_drawer,
                                false,
                                cx.listener(|view, _, _, cx| {
                                    view.show_branches_drawer = !view.show_branches_drawer;
                                    if view.show_branches_drawer
                                        && view.active_branch_snapshot().is_none()
                                        && !view.workspace.daily.branches_loading
                                    {
                                        view.dispatch_daily(
                                            githalo::workspace::DailyAction::LoadBranches,
                                            cx,
                                        );
                                    }
                                    view.save_preferences();
                                    cx.notify();
                                }),
                            )
                            .rounded_t(px(7.)))
                            .child(settings_toggle_row(
                                "settings-toggle-branches-panel",
                                tr("Log 独立分支树分栏", "Standalone Log Branches Column"),
                                tr(
                                    "在提交图左侧展开全高分支与标签筛选分栏",
                                    "Show a full-height Branches & Tags column beside the log",
                                ),
                                Some(mod_key),
                                self.show_branches_panel,
                                true,
                                cx.listener(|view, _, _, cx| {
                                    view.toggle_branches_panel(cx);
                                }),
                            ))
                            .child(settings_toggle_row(
                                "settings-toggle-details",
                                tr("提交详情与变更文件", "Commit Details & Changed Files"),
                                tr(
                                    "选中提交时展示提交元信息、变更文件树与内联 Diff",
                                    "Display commit metadata, changed files tree, and inline diff",
                                ),
                                None,
                                show_details,
                                true,
                                cx.listener(|view, _, _, cx| {
                                    view.show_commit_details = !view.show_commit_details;
                                    view.save_preferences();
                                    view.refresh_app_menus(cx);
                                    cx.notify();
                                }),
                            ))
                            .child(
                                div()
                                    .border_t_1()
                                    .border_color(rgb(theme().border))
                                    .px(px(14.))
                                    .py(px(11.))
                                    .when(!show_details, |row| row.opacity(0.45))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(theme().text))
                                                    .child(tr(
                                                        "提交详情停靠位置",
                                                        "Commit Details Position",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .line_height(px(16.))
                                                    .text_color(rgb(theme().subtle))
                                                    .child(tr(
                                                        "支持停靠在提交历史右侧（竖排）或下方（横向文件树 + 全宽 Diff）",
                                                        "Dock beside the log (right) or below the log (horizontal tree + wide diff)",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(3.))
                                            .rounded(px(6.))
                                            .bg(rgb(theme().sidebar_bg))
                                            .p(px(3.))
                                            .children(
                                                [
                                                    (CommitDetailsPosition::Right, Icon::PanelRight),
                                                    (CommitDetailsPosition::Bottom, Icon::PanelBottom),
                                                ]
                                                .into_iter()
                                                .enumerate()
                                                .map(|(i, (pos, ico))| {
                                                    let active = self.commit_details_position == pos
                                                        && show_details;
                                                    let btn = icon_text_button(
                                                        ("settings-commit-details-pos", i),
                                                        ico,
                                                        pos.label(),
                                                        active,
                                                        show_details,
                                                    )
                                                    .aria_selected(active);
                                                    if show_details {
                                                        btn.on_click(cx.listener(
                                                            move |view, _, _, cx| {
                                                                view.set_commit_details_position(
                                                                    pos, cx,
                                                                );
                                                            },
                                                        ))
                                                    } else {
                                                        btn
                                                    }
                                                }),
                                            ),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(settings_section_label(tr("差异对比视图", "DIFF VIEWER")))
                    .child(settings_card().child(settings_toggle_row(
                        "settings-toggle-split-diff",
                        tr(
                            "默认左右并排对比（Side-by-Side）",
                            "Side-by-Side Diff by Default",
                        ),
                        tr(
                            "并排对比变更并启用词级行内差异高亮；关闭则使用统一视图",
                            "Compare old and new side by side with inline word highlights",
                        ),
                        None,
                        self.diff_side_by_side,
                        false,
                        cx.listener(|view, _, _, cx| {
                            view.set_diff_side_by_side(!view.diff_side_by_side, cx);
                        }),
                    )
                    .rounded(px(7.)))),
            )
    }

    fn settings_shortcuts_pane(&self) -> Div {
        let m = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl"
        };
        let shift = if cfg!(target_os = "macos") {
            "⇧"
        } else {
            "Shift"
        };

        let nav_shortcuts: Vec<(Vec<&'static str>, &'static str)> = vec![
            (
                vec![m, shift, "P"],
                tr("在更多操作中查找", "Find an action in More Actions"),
            ),
            (
                vec![m, "L"],
                tr("聚焦提交日志搜索与筛选框", "Focus Commit Log Search"),
            ),
            (
                vec![m, "B"],
                tr(
                    "切换 Log 左侧独立分支分栏",
                    "Toggle Standalone Branches Column",
                ),
            ),
            (
                vec![m, "\\"],
                tr("显示或隐藏左侧主边栏", "Toggle Primary Sidebar"),
            ),
            (
                vec![m, "=", "/", "-"],
                tr(
                    "放大 / 缩小界面比例（0 重置）",
                    "Zoom Interface In / Out (0 Reset)",
                ),
            ),
            (
                vec!["Esc"],
                tr("关闭当前弹窗或上下文菜单", "Dismiss Dialog or Menu"),
            ),
        ];

        let git_shortcuts: Vec<(Vec<&'static str>, &'static str)> = vec![
            (
                vec![m, "K"],
                tr("切换到 Commit 工作区变更面板", "Open Commit Changes Panel"),
            ),
            (
                vec![m, "T"],
                tr("打开当前分支 Pull 拉取弹窗", "Pull Current Branch"),
            ),
            (
                vec![m, shift, "K"],
                tr("打开当前分支 Push 推送弹窗", "Push Current Branch"),
            ),
            (
                vec![m, shift, "T"],
                tr("获取远端更新（Fetch）", "Fetch Remote Updates"),
            ),
            (
                vec!["F2"],
                tr("在分支树中重命名选中分支", "Rename Selected Branch"),
            ),
            (
                vec!["⌫"],
                tr("在分支树中删除选中分支", "Delete Selected Branch"),
            ),
        ];

        let render_group = |title: &'static str, rows: Vec<(Vec<&'static str>, &'static str)>| {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(settings_section_label(title))
                .child(settings_card().children(rows.into_iter().enumerate().map(
                    |(idx, (keys, desc))| {
                        div()
                            .when(idx > 0, |row| {
                                row.border_t_1().border_color(rgb(theme().border))
                            })
                            .px(px(14.))
                            .py(px(8.5))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .child(
                                elide(desc)
                                    .flex_1()
                                    .text_size(px(12.))
                                    .text_color(rgb(theme().text)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .flex_shrink_0()
                                    .children(keys.into_iter().map(|k| {
                                        if k == "/" {
                                            div()
                                                .px(px(2.))
                                                .text_size(px(10.5))
                                                .text_color(rgb(theme().subtle))
                                                .child("/")
                                        } else {
                                            keycap(k)
                                        }
                                    })),
                            )
                    },
                )))
        };

        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(render_group(
                tr("导航与视图", "NAVIGATION & VIEW"),
                nav_shortcuts,
            ))
            .child(render_group(
                tr("GIT 与分支操作", "GIT & BRANCHES"),
                git_shortcuts,
            ))
    }
}

fn settings_section_label(title: &'static str) -> Div {
    div()
        .px(px(2.))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme().muted))
        .child(title)
}

fn settings_card() -> Div {
    div()
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(theme().border))
        .bg(rgb(theme().card))
        .overflow_hidden()
        .flex()
        .flex_col()
}

fn radio_dot(selected: bool) -> Div {
    div()
        .size(px(15.))
        .flex_shrink_0()
        .rounded(px(999.))
        .border_1()
        .border_color(rgb(if selected {
            theme().brand
        } else {
            theme().border_strong
        }))
        .bg(rgb(if selected {
            theme().brand
        } else {
            theme().panel
        }))
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |dot| {
            dot.child(
                div()
                    .size(px(5.5))
                    .rounded(px(999.))
                    .bg(rgb(theme().primary_text)),
            )
        })
}

fn toggle_switch(checked: bool) -> Div {
    let t = theme();
    div()
        .w(px(34.))
        .h(px(19.))
        .flex_shrink_0()
        .rounded(px(999.))
        .p(px(2.))
        .bg(rgb(if checked {
            t.primary_bg
        } else {
            t.border_strong
        }))
        .flex()
        .items_center()
        .when(checked, |s| s.justify_end())
        .when(!checked, |s| s.justify_start())
        .child(div().size(px(15.)).rounded(px(999.)).bg(rgb(if checked {
            t.primary_text
        } else {
            t.panel
        })))
}

fn keycap(label: &'static str) -> Div {
    div()
        .min_w(px(21.))
        .h(px(20.))
        .px(px(5.5))
        .rounded(px(4.))
        .bg(rgb(theme().panel))
        .border_1()
        .border_color(rgb(theme().border_strong))
        .flex()
        .items_center()
        .justify_center()
        .font_family(crate::ui::history::mono_font())
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(theme().text))
        .child(label)
}

fn settings_toggle_row(
    id: &'static str,
    title: &'static str,
    description: &'static str,
    shortcut: Option<&'static str>,
    checked: bool,
    with_top_divider: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(title)
        .aria_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .tab_index(0)
        .when(with_top_divider, |row| {
            row.border_t_1().border_color(rgb(theme().border))
        })
        .px(px(14.))
        .py(px(11.))
        .hover(|s| s.bg(rgb(theme().hover)))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(14.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme().text))
                                .child(title),
                        )
                        .when_some(shortcut, |row, sc| row.child(keycap(sc))),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(15.5))
                        .text_color(rgb(theme().subtle))
                        .child(description),
                ),
        )
        .child(toggle_switch(checked))
        .on_click(on_click)
}
