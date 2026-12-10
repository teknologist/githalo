use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use githalo::i18n::{is_zh, tr};
use githalo::shelf::{ShelfEntry, ShelfSnapshot};
use githalo::workspace::{Action, Panel, ShelfAction};
use githalo::worktree::WorktreeTarget;
use gpui::{
    AnyElement, Context, Div, Entity, Focusable, FontWeight, Pixels, Role, ScrollStrategy, Toggled,
    UniformListScrollHandle, Window, div, prelude::*, px, rgb, uniform_list,
};

use super::components::*;
use super::daily::check_indicator;
use super::history::{DiffSyntaxJob, ExpandOmittedFn, ParsedPatch, render_patch_view_with_options};
use super::operations::review_detail;
use super::overlay::{Dialog, MenuKind, Overlay, dialog_heading, menu_item};
use super::{Confirm, DesktopView, FullscreenDiffSource, StashSubTab, TextField};

#[derive(Default)]
pub(super) struct ShelfUi {
    worktree: Option<WorktreeTarget>,
    selected: Option<String>,
    checked_files: std::collections::BTreeSet<PathBuf>,
    entries_scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    diff_scroll: UniformListScrollHandle,
    patch: Option<(Arc<str>, Rc<ParsedPatch>)>,
    diff_block_idx: usize,
}

impl ShelfUi {
    pub(super) fn patch_rc(&self) -> Option<Rc<ParsedPatch>> {
        self.patch.as_ref().map(|(_, p)| p.clone())
    }

    pub(super) fn rehighlight_patch(&self) -> Option<(Rc<ParsedPatch>, DiffSyntaxJob)> {
        let (_, patch) = self.patch.as_ref()?;
        let job = patch.prepare_rehighlight()?;
        Some((patch.clone(), job))
    }
}

pub(super) struct ShelveForm {
    pub(super) target: WorktreeTarget,
    pub(super) paths: Vec<PathBuf>,
    pub(super) name_input: Entity<TextField>,
    pub(super) keep_local: bool,
}

pub(super) struct UnshelveDialog {
    pub(super) snapshot: Arc<ShelfSnapshot>,
    pub(super) entry: ShelfEntry,
    pub(super) keep_entry: bool,
    pub(super) paths: Vec<PathBuf>,
}

pub(super) struct DeleteShelfDialog {
    pub(super) snapshot: Arc<ShelfSnapshot>,
    pub(super) entry: ShelfEntry,
}

impl DesktopView {
    pub(super) fn rebuild_shelf_patch_for_tab_size(&mut self, cx: &mut Context<Self>) {
        if let Some((diff, _)) = self.shelf_ui.patch.take() {
            let (patch, job) = ParsedPatch::new_async(&diff);
            let patch = Rc::new(patch);
            self.schedule_patch_highlight(&patch, job, cx);
            self.shelf_ui.patch = Some((diff, patch));
        }
    }

    pub(super) fn sync_shelf_view(&mut self, cx: &mut Context<Self>) {
        let worktree = self.active_worktree();
        if self.shelf_ui.worktree.as_ref() != worktree {
            self.shelf_ui.worktree = worktree.cloned();
            self.shelf_ui.selected = None;
            self.shelf_ui.checked_files.clear();
            self.shelf_ui.entries_scroll = UniformListScrollHandle::new();
            self.shelf_ui.files_scroll = UniformListScrollHandle::new();
        }
        let selected_id = self
            .workspace
            .shelves
            .selected
            .as_ref()
            .map(|e| e.id.clone());
        if self.shelf_ui.selected != selected_id {
            self.shelf_ui.selected = selected_id;
            self.shelf_ui.checked_files = self
                .workspace
                .shelves
                .selected
                .iter()
                .flat_map(|e| e.files.iter().map(|f| f.path.clone()))
                .collect();
            self.shelf_ui.files_scroll = UniformListScrollHandle::new();
        }
        let diff = self.workspace.shelves.diff.as_ref();
        let current_tab = githalo::code_style::tab_size();
        match (diff, self.shelf_ui.patch.as_ref()) {
            (Some(diff), Some((prev, patch)))
                if Arc::ptr_eq(diff, prev) && patch.tab_size == current_tab => {}
            (Some(diff), Some((prev, _))) if Arc::ptr_eq(diff, prev) => {
                let (patch, job) = ParsedPatch::new_async(diff);
                let patch = Rc::new(patch);
                self.schedule_patch_highlight(&patch, job, cx);
                self.shelf_ui.patch = Some((diff.clone(), patch));
            }
            (None, None) => {}
            (diff, _) => {
                self.shelf_ui.diff_scroll = UniformListScrollHandle::new();
                self.shelf_ui.diff_block_idx = 0;
                if let Some(d) = diff {
                    let (patch, job) = ParsedPatch::new_async(d);
                    let patch = Rc::new(patch);
                    self.schedule_patch_highlight(&patch, job, cx);
                    self.shelf_ui.patch = Some((d.clone(), patch));
                } else {
                    self.shelf_ui.patch = None;
                }
            }
        }
        self.apply_pending_fullscreen_scroll(FullscreenDiffSource::Shelf);
    }

    pub(super) fn scroll_fullscreen_shelf_diff_to_line(&mut self, target_line: usize) {
        if self.workspace.shelves.diff_loading {
            return;
        }
        if let Some((_, patch)) = self.shelf_ui.patch.as_ref()
            && let Some(row) = patch.row_for_new_line(target_line, self.diff_side_by_side, true)
        {
            self.shelf_ui
                .diff_scroll
                .scroll_to_item(row, ScrollStrategy::Center);
            self.fullscreen_pending_line = None;
        }
    }

    fn jump_shelf_diff_block(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((_, patch)) = self.shelf_ui.patch.as_ref() else {
            return;
        };
        let count = if self.diff_side_by_side {
            patch.diff_blocks.len()
        } else {
            patch.unified_block_rows.len()
        };
        if count == 0 {
            return;
        }
        let next = if delta < 0 {
            if self.shelf_ui.diff_block_idx == 0 {
                count - 1
            } else {
                (self.shelf_ui.diff_block_idx - 1).min(count - 1)
            }
        } else {
            (self.shelf_ui.diff_block_idx + 1) % count
        };
        self.shelf_ui.diff_block_idx = next;
        let visible_row = if self.diff_side_by_side {
            patch
                .visible_diff_blocks
                .get(next)
                .map(|b| b.start_row)
                .unwrap_or_else(|| {
                    let raw = patch.diff_blocks[next].start_row;
                    patch.visible_split_rows.binary_search(&raw).unwrap_or(raw)
                })
        } else {
            patch.unified_block_rows[next]
        };
        self.shelf_ui
            .diff_scroll
            .scroll_to_item(visible_row, ScrollStrategy::Center);
        cx.notify();
    }

    pub(super) fn dispatch_shelf(&mut self, action: ShelfAction, cx: &mut Context<Self>) {
        self.dispatch(Action::Shelf(Box::new(action)), cx);
    }

    pub(super) fn shelf_patch_available(&self) -> bool {
        self.workspace.panel == Panel::Stash && self.stash_sub_tab == StashSubTab::Shelf
    }

    pub(super) fn shelf_patch_open(&self) -> bool {
        self.shelf_patch_available() && self.task_workspace_active
    }

    pub(super) fn show_shelf_patch(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.shelf_patch_available() {
            self.task_workspace_active = active;
            cx.notify();
        }
    }

    pub(super) fn close_shelf_patch(&mut self, cx: &mut Context<Self>) {
        self.task_workspace_active = false;
        self.dispatch_shelf(ShelfAction::CloseDiff, cx);
    }

    pub(super) fn open_shelve_dialog(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        let default_name = if paths.len() == 1 {
            if is_zh() {
                format!("搁置 {}", paths[0].display())
            } else {
                format!("Shelve {}", paths[0].display())
            }
        } else {
            String::new()
        };
        let name_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "可选：Shelf 说明（留空自动命名）",
                    "Optional: Shelf name (auto-named if empty)",
                ),
                default_name,
                false,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::Shelve(ShelveForm {
                target,
                paths,
                name_input: name_input.clone(),
                keep_local: false,
            }),
            window,
            cx,
        );
        name_input.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn shelf_snapshot(&self) -> Option<&Arc<ShelfSnapshot>> {
        self.workspace
            .shelves
            .snapshot
            .as_ref()
            .filter(|snapshot| Some(snapshot.worktree()) == self.active_worktree())
    }

    pub(super) fn shelf_entries_body(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.workspace.shelves;
        let snapshot = self.shelf_snapshot().cloned();

        let entries_view: AnyElement = match &snapshot {
            Some(snap) if !snap.entries().is_empty() => {
                let snap = snap.clone();
                let selected_id = state.selected.as_ref().map(|s| s.id.clone());
                let count = snap.entries().len();
                uniform_list(
                    "shelf-entries",
                    count,
                    cx.processor(move |_view, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|idx| {
                                let entry = snap.entries().get(idx)?;
                                let is_selected = selected_id.as_deref() == Some(entry.id.as_str());
                                let click_snap = snap.clone();
                                let click_entry = entry.clone();
                                Some(
                                    div().pb(px(4.)).child(
                                        div()
                                            .id(("shelf-entry", idx))
                                            .role(Role::ListItem)
                                            .aria_selected(is_selected)
                                            .tab_index(0)
                                            .h(px(50.))
                                            .px(px(8.))
                                            .py(px(5.))
                                            .rounded(px(5.))
                                            .border_1()
                                            .border_color(rgb(if is_selected {
                                                theme().active_border
                                            } else {
                                                theme().border
                                            }))
                                            .bg(rgb(if is_selected {
                                                theme().active
                                            } else {
                                                theme().card
                                            }))
                                            .hover(move |s| {
                                                s.bg(rgb(if is_selected {
                                                    theme().active
                                                } else {
                                                    theme().hover
                                                }))
                                            })
                                            .flex()
                                            .flex_col()
                                            .justify_center()
                                            .gap(px(3.))
                                            .child(
                                                elide(entry.name.clone())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(theme().text)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(5.))
                                                    .child(pill(
                                                        entry.branch.clone(),
                                                        theme().accent_bg,
                                                        theme().accent_border,
                                                        theme().link,
                                                    ))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.))
                                                            .text_color(rgb(theme().subtle))
                                                            .child(format!(
                                                                "{} · {}",
                                                                if is_zh() {
                                                                    format!(
                                                                        "{} 文件",
                                                                        entry.files.len()
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "{} files",
                                                                        entry.files.len()
                                                                    )
                                                                },
                                                                saved_at_label(
                                                                    entry.created_at_secs as i64
                                                                )
                                                            )),
                                                    ),
                                            )
                                            .aria_label(format!(
                                                "{} · {} · {}",
                                                entry.name,
                                                entry.branch,
                                                saved_at_label(entry.created_at_secs as i64)
                                            ))
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.task_workspace_active = true;
                                                view.dispatch_shelf(
                                                    ShelfAction::SelectEntry {
                                                        snapshot: click_snap.clone(),
                                                        entry: click_entry.clone(),
                                                    },
                                                    cx,
                                                );
                                            })),
                                    ),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.shelf_ui.entries_scroll)
                .flex_1()
                .min_h_0()
                .px(px(6.))
                .py(px(4.))
                .into_any_element()
            }
            _ if state.loading => {
                empty(tr("正在读取 Shelf…", "Loading shelves…")).into_any_element()
            }
            Some(_) => empty(tr("暂无 Shelf 条目", "No saved shelves")).into_any_element(),
            None => empty(tr("暂未读取到 Shelf 列表", "Shelf list unavailable")).into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(entries_view)
    }

    fn shelf_file_list(&self, selected: Option<&ShelfEntry>, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.workspace.shelves;
        match selected {
            Some(entry) if !entry.files.is_empty() => {
                let entry = entry.clone();
                let selected_file = state.selected_file.clone();
                let count = entry.files.len();
                uniform_list(
                    "shelf-files",
                    count,
                    cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|idx| {
                                let file = entry.files.get(idx)?;
                                let is_open = selected_file.as_ref() == Some(file);
                                let color = match file.status.as_str() {
                                    "A" => theme().success,
                                    "U" | "?" => theme().untracked_fg,
                                    "D" => theme().error,
                                    "R" | "C" => theme().warning,
                                    _ => theme().link,
                                };
                                let status_badge = if file.status == "?" {
                                    "U"
                                } else {
                                    file.status.as_str()
                                };
                                let checked = view.shelf_ui.checked_files.contains(&file.path);
                                let check_path = file.path.clone();
                                let expected_id = entry.id.clone();
                                let click_entry = entry.clone();
                                let click_file = file.clone();
                                Some(
                                    div().pb(px(2.)).child(
                                        div()
                                            .id(("shelf-file", idx))
                                            .role(Role::ListItem)
                                            .aria_selected(is_open)
                                            .tab_index(0)
                                            .h(px(24.))
                                            .px(px(7.))
                                            .rounded(px(4.))
                                            .when(is_open, |r| r.bg(rgb(theme().active)))
                                            .hover(move |s| {
                                                s.bg(rgb(if is_open {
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
                                                    .id(("restore-shelf-file", idx))
                                                    .role(Role::CheckBox)
                                                    .aria_label(format!(
                                                        "{} {}",
                                                        tr("恢复文件", "Restore file"),
                                                        file.path.display()
                                                    ))
                                                    .aria_toggled(if checked {
                                                        Toggled::True
                                                    } else {
                                                        Toggled::False
                                                    })
                                                    .tab_index(0)
                                                    .px(px(4.))
                                                    .child(check_indicator(checked))
                                                    .on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            cx.stop_propagation();
                                                            if view.shelf_ui.selected.as_deref()
                                                                == Some(expected_id.as_str())
                                                            {
                                                                if !view
                                                                    .shelf_ui
                                                                    .checked_files
                                                                    .remove(&check_path)
                                                                {
                                                                    view.shelf_ui
                                                                        .checked_files
                                                                        .insert(check_path.clone());
                                                                }
                                                                cx.notify();
                                                            }
                                                        },
                                                    )),
                                            )
                                            .child(icon(Icon::File, color))
                                            .child(elide(file.path.display().to_string()).flex_1())
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(color))
                                                    .child(status_badge.to_owned()),
                                            )
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                view.task_workspace_active = true;
                                                view.dispatch_shelf(
                                                    ShelfAction::SelectFile {
                                                        entry: click_entry.clone(),
                                                        file: click_file.clone(),
                                                    },
                                                    cx,
                                                );
                                            })),
                                    ),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.shelf_ui.files_scroll)
                .flex_1()
                .min_h_0()
                .px(px(6.))
                .py(px(4.))
                .into_any_element()
            }
            Some(_) => {
                empty(tr("此 Shelf 不包含文件", "This shelf has no files")).into_any_element()
            }
            None => empty(tr(
                "选择 Shelf 条目查看文件",
                "Select a shelf entry to view files",
            ))
            .into_any_element(),
        }
    }

    pub(super) fn shelf_operation_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (Some(snapshot), Some(entry)) = (
            self.shelf_snapshot().cloned(),
            self.workspace.shelves.selected.clone(),
        ) else {
            return Vec::new();
        };
        vec![menu_item(
            "delete-shelf-entry",
            tr("删除此 Shelf…", "Delete this shelf…"),
            None,
            cx,
            move |v, _, w, cx| {
                v.close_overlay(w, cx);
                if v.workspace.shelves.selected.as_ref() == Some(&entry) && v.daily_can_write() {
                    v.open_confirmation(
                        Dialog::DeleteShelf(DeleteShelfDialog {
                            snapshot: snapshot.clone(),
                            entry: entry.clone(),
                        }),
                        w,
                        cx,
                    )
                }
            },
        )]
    }

    pub(super) fn shelf_patch(&self, _available: Pixels, cx: &mut Context<Self>) -> Div {
        let state = &self.workspace.shelves;
        let Some(entry) = state.selected.as_ref() else {
            return if let Some(error) = &state.error {
                workspace_empty(
                    Icon::Shelve,
                    tr("无法读取 Shelf", "Could not load shelves"),
                    error.clone(),
                )
                .child(
                    text_button("retry-shelf", tr("重试", "Retry"), false).on_click(
                        cx.listener(|v, _, _, cx| v.dispatch_shelf(ShelfAction::Reload, cx)),
                    ),
                )
            } else if state.loading {
                workspace_empty(Icon::Refresh, tr("正在读取 Shelf", "Loading shelves"), "")
            } else {
                workspace_empty(
                    Icon::Shelve,
                    tr("还没有搁置的改动", "No shelved changes yet"),
                    tr(
                        "把正在进行的更改存为命名补丁，之后可以选择要恢复的文件。",
                        "Save a named patch, then choose which files to restore.",
                    ),
                )
                .child(
                    command_button(
                        "first-shelf",
                        tr("搁置改动…", "Shelve changes…"),
                        true,
                        self.daily_can_write(),
                    )
                    .when(self.daily_can_write(), |b| {
                        b.on_click(
                            cx.listener(|v, _, w, cx| v.open_shelve_dialog(Vec::new(), w, cx)),
                        )
                    }),
                )
            };
        };
        let title = state
            .selected_file
            .as_ref()
            .map(|f| f.path.display().to_string())
            .unwrap_or_else(|| "Diff".to_owned());
        let count = self.shelf_ui.checked_files.len();
        let writable = self.daily_can_write() && !state.loading && count > 0;
        let label = if is_zh() {
            format!("恢复所选文件（{count}）…")
        } else {
            format!("Restore selected ({count})…")
        };
        let sub = format!(
            "Shelf  ·  {}  ·  {}",
            entry.branch,
            saved_at_label(entry.created_at_secs as i64)
        );
        let content = if state.diff_loading {
            empty(tr("正在读取 Shelf 补丁…", "Loading Shelf patch…")).into_any_element()
        } else if let Some((_, patch)) = self.shelf_ui.patch.clone() {
            let weak = cx.entity().downgrade();
            let on_expand_omitted: ExpandOmittedFn = Rc::new(
                move |line: usize, window: &mut Window, app: &mut gpui::App| {
                    let _ = weak.update(app, |view, cx| {
                        view.enter_fullscreen_diff(
                            FullscreenDiffSource::Shelf,
                            false,
                            Some(line),
                            window,
                            cx,
                        );
                    });
                },
            );
            render_patch_view_with_options(
                "shelf-patch-lines",
                patch,
                self.diff_side_by_side,
                &self.shelf_ui.diff_scroll,
                tr("变更前（Before）", "Before"),
                tr("Shelf 补丁", "Shelved"),
                None,
                Some(on_expand_omitted),
                Some(self.diff_selection_host(cx)),
            )
        } else {
            empty(tr(
                "选择 Shelf 文件后预览补丁 Diff",
                "Select a Shelf file to preview its Diff",
            ))
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                workspace_header(entry.name.clone(), sub)
                    .child(
                        command_button("unshelve-selected", label, true, writable).when(
                            writable,
                            |b| {
                                b.on_click(cx.listener(|v, _, w, cx| {
                                    if let (Some(snapshot), Some(entry)) = (
                                        v.shelf_snapshot().cloned(),
                                        v.workspace.shelves.selected.clone(),
                                    ) {
                                        let partial =
                                            v.shelf_ui.checked_files.len() < entry.files.len();
                                        let paths =
                                            v.shelf_ui.checked_files.iter().cloned().collect();
                                        v.open_confirmation(
                                            Dialog::Unshelve(UnshelveDialog {
                                                snapshot,
                                                entry,
                                                paths,
                                                keep_entry: partial,
                                            }),
                                            w,
                                            cx,
                                        )
                                    }
                                }))
                            },
                        ),
                    )
                    .child(
                        icon_button(
                            "shelf-more",
                            Icon::More,
                            tr("更多 Shelf 操作", "More shelf actions"),
                        )
                        .on_click(cx.listener(
                            |v, e: &gpui::ClickEvent, w, cx| {
                                v.open_menu(MenuKind::ShelfActions, e.position(), w, cx)
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .px(px(14.))
                    .py(px(5.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme().muted))
                    .child(format!(
                        "{}  ·  {}",
                        tr("补丁文件", "Patch files"),
                        entry.files.len()
                    )),
            )
            .child(
                div()
                    .h(px(entry.files.len().clamp(1, 4) as f32 * 26. + 8.))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .child(self.shelf_file_list(Some(entry), cx)),
            )
            .child(
                div()
                    .h(gpui::rems(2.1))
                    .flex_shrink_0()
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .bg(rgb(theme().sidebar_bg))
                    .border_y_1()
                    .border_color(rgb(theme().border))
                    .child(elide(title).flex_1())
                    .child(self.diff_whitespace_controls("shelf-diff-ws", false, cx))
                    .child(self.diff_mode_toggle("shelf-diff-mode", cx))
                    .child(
                        icon_button(
                            "fullscreen-shelf-diff",
                            Icon::Maximize,
                            tr("全屏查看补丁对比", "Fullscreen Patch Diff"),
                        )
                        .size(px(23.))
                        .when(state.selected_file.is_some(), |btn| {
                            btn.on_click(cx.listener(|view, _, window, cx| {
                                view.enter_fullscreen_diff(
                                    FullscreenDiffSource::Shelf,
                                    false,
                                    None,
                                    window,
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
            .child(if let Some(err) = &state.error {
                workspace_empty(
                    Icon::File,
                    tr("无法读取文件补丁", "Could not load patch"),
                    err.clone(),
                )
                .child(
                    text_button("retry-shelf-file", tr("重试", "Retry"), false).on_click(
                        cx.listener(|v, _, _, cx| {
                            if let (Some(entry), Some(file)) = (
                                v.workspace.shelves.selected.clone(),
                                v.workspace.shelves.selected_file.clone(),
                            ) {
                                v.dispatch_shelf(ShelfAction::SelectFile { entry, file }, cx);
                            }
                        }),
                    ),
                )
                .into_any_element()
            } else {
                content
            })
    }

    pub(super) fn render_fullscreen_shelf_diff(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.workspace.shelves;
        let (Some(entry), Some(file)) = (state.selected.clone(), state.selected_file.clone())
        else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(rgb(theme().panel))
                .child(
                    self.fullscreen_header_shell(cx).child(
                        self.fullscreen_drag_region().child(
                            elide(tr("Shelf 补丁对比", "Shelf Patch Diff"))
                                .flex_1()
                                .min_w_0(),
                        ),
                    ),
                )
                .child(empty(tr("未选择 Shelf 文件", "No shelf file selected")));
        };
        let count = self.shelf_ui.checked_files.len();
        let writable = self.daily_can_write() && !state.loading && count > 0;
        let label = if is_zh() {
            format!("恢复所选文件（{count}）…")
        } else {
            format!("Restore selected ({count})…")
        };
        let current_idx = entry.files.iter().position(|f| f == &file);
        let prev_file = current_idx
            .filter(|&i| i > 0)
            .and_then(|i| entry.files.get(i - 1))
            .cloned();
        let next_file = current_idx.and_then(|i| entry.files.get(i + 1)).cloned();
        let counter = current_idx.map(|i| format!("{} / {}", i + 1, entry.files.len()));
        let diff_count = self.shelf_ui.patch.as_ref().map_or(0, |(_, p)| {
            if self.diff_side_by_side {
                p.diff_blocks.len()
            } else {
                p.unified_block_rows.len()
            }
        });

        let header = self
            .fullscreen_header_shell(cx)
            .child(
                command_button("fs-shelf-prev-diff", "↑", false, diff_count > 0)
                    .h(px(23.))
                    .px(px(6.))
                    .tooltip(tooltip(tr("上一处差异", "Previous difference").to_owned()))
                    .when(diff_count > 0, |btn| {
                        btn.on_click(cx.listener(|view, _, _, cx| {
                            view.jump_shelf_diff_block(-1, cx);
                        }))
                    }),
            )
            .child(
                command_button("fs-shelf-next-diff", "↓", false, diff_count > 0)
                    .h(px(23.))
                    .px(px(6.))
                    .tooltip(tooltip(tr("下一处差异", "Next difference").to_owned()))
                    .when(diff_count > 0, |btn| {
                        btn.on_click(cx.listener(|view, _, _, cx| {
                            view.jump_shelf_diff_block(1, cx);
                        }))
                    }),
            )
            .child(
                div()
                    .w(px(1.))
                    .h(px(14.))
                    .mx(px(2.))
                    .bg(rgb(theme().border)),
            )
            .child(
                command_button("fs-shelf-prev-file", "←", false, prev_file.is_some())
                    .h(px(23.))
                    .px(px(7.))
                    .tooltip(tooltip(tr("上一个文件", "Previous file").to_owned()))
                    .when_some(prev_file, |btn, prev| {
                        let e = entry.clone();
                        btn.on_click(cx.listener(move |view, _, _, cx| {
                            view.dispatch_shelf(
                                ShelfAction::SelectFile {
                                    entry: e.clone(),
                                    file: prev.clone(),
                                },
                                cx,
                            );
                        }))
                    }),
            )
            .when_some(counter, |bar, text| {
                bar.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.))
                        .text_color(rgb(theme().subtle))
                        .child(text),
                )
            })
            .child(
                command_button("fs-shelf-next-file", "→", false, next_file.is_some())
                    .h(px(23.))
                    .px(px(7.))
                    .tooltip(tooltip(tr("下一个文件", "Next file").to_owned()))
                    .when_some(next_file, |btn, next| {
                        let e = entry.clone();
                        btn.on_click(cx.listener(move |view, _, _, cx| {
                            view.dispatch_shelf(
                                ShelfAction::SelectFile {
                                    entry: e.clone(),
                                    file: next.clone(),
                                },
                                cx,
                            );
                        }))
                    }),
            )
            .child(
                self.fullscreen_drag_region()
                    .child(pill(
                        entry.name.clone(),
                        theme().brand_bg,
                        theme().brand_border,
                        theme().brand_text,
                    ))
                    .child(
                        elide(file.path.display().to_string())
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM),
                    ),
            )
            .child(self.diff_whitespace_controls("fs-shelf-diff-ws", false, cx))
            .child(self.diff_mode_toggle("fs-shelf-diff-mode", cx))
            .child(
                command_button("fs-unshelve-selected", label, true, writable)
                    .h(px(23.))
                    .when(writable, |b| {
                        b.on_click(cx.listener(|v, _, w, cx| {
                            if let (Some(snapshot), Some(entry)) = (
                                v.shelf_snapshot().cloned(),
                                v.workspace.shelves.selected.clone(),
                            ) {
                                let partial = v.shelf_ui.checked_files.len() < entry.files.len();
                                let paths = v.shelf_ui.checked_files.iter().cloned().collect();
                                v.open_confirmation(
                                    Dialog::Unshelve(UnshelveDialog {
                                        snapshot,
                                        entry,
                                        paths,
                                        keep_entry: partial,
                                    }),
                                    w,
                                    cx,
                                )
                            }
                        }))
                    }),
            )
            .child(
                icon_button(
                    "fs-shelf-more",
                    Icon::More,
                    tr("更多 Shelf 操作", "More shelf actions"),
                )
                .size(px(23.))
                .on_click(cx.listener(|v, e: &gpui::ClickEvent, w, cx| {
                    v.open_menu(MenuKind::ShelfActions, e.position(), w, cx)
                })),
            );

        let body = if let Some(err) = &state.error {
            workspace_empty(
                Icon::File,
                tr("无法读取文件补丁", "Could not load patch"),
                err.clone(),
            )
            .child(
                text_button("fs-retry-shelf-file", tr("重试", "Retry"), false).on_click(
                    cx.listener(|v, _, _, cx| {
                        if let (Some(entry), Some(file)) = (
                            v.workspace.shelves.selected.clone(),
                            v.workspace.shelves.selected_file.clone(),
                        ) {
                            v.dispatch_shelf(ShelfAction::SelectFile { entry, file }, cx);
                        }
                    }),
                ),
            )
            .into_any_element()
        } else if state.diff_loading {
            empty(tr("正在读取 Shelf 补丁…", "Loading Shelf patch…")).into_any_element()
        } else if let Some((_, patch)) = self.shelf_ui.patch.clone() {
            render_patch_view_with_options(
                "fullscreen-shelf-patch-lines",
                patch,
                self.diff_side_by_side,
                &self.shelf_ui.diff_scroll,
                tr("变更前（Before）", "Before"),
                tr("Shelf 补丁", "Shelved"),
                None,
                None,
                Some(self.diff_selection_host(cx)),
            )
        } else {
            empty(tr(
                "选择 Shelf 文件后预览补丁 Diff",
                "Select a Shelf file to preview its Diff",
            ))
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme().panel))
            .child(header)
            .child(body)
    }

    pub(super) fn shelve_dialog(&self, form: &ShelveForm, cx: &mut Context<Self>) -> Div {
        let enabled = self.daily_can_write() && self.active_worktree() == Some(&form.target);
        let scope = if form.paths.is_empty() {
            tr(
                "当前仓库全部非冲突改动",
                "All non-conflicted changes in this repository",
            )
            .to_owned()
        } else {
            form.paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(if is_zh() { "、" } else { ", " })
        };
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(|view, _: &Confirm, window, cx| view.submit_shelve(window, cx)))
            .child(dialog_heading(tr("搁置改动到 Shelf", "Shelve Changes")))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&form.target.root).display().to_string(),
            ))
            .child(review_detail(tr("搁置范围", "Scope"), scope))
            .child(form.name_input.clone())
            .child(
                div()
                    .id("shelve-keep-local")
                    .role(Role::CheckBox)
                    .aria_label(tr("保留本地改动", "Keep local changes"))
                    .aria_toggled(if form.keep_local {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(4.))
                    .px(px(4.))
                    .py(px(3.))
                    .hover(|r| r.bg(rgb(theme().hover)))
                    .child(check_indicator(form.keep_local))
                    .child(tr(
                        "仅保存补丁副本，保留本地工作区改动",
                        "Save patch copy only and keep local working-tree changes",
                    ))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(Overlay::Dialog(Dialog::Shelve(form))) = &mut view.overlay {
                            form.keep_local = !form.keep_local;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(theme().subtle))
                    .child(tr(
                        "Shelf 以独立补丁保存，不影响 git stash list。",
                        "Shelves are stored as standalone patches without modifying git stash list.",
                    )),
            )
            .child(self.review_buttons(
                "confirm-shelve",
                tr("搁置到 Shelf", "Shelve"),
                enabled,
                Self::submit_shelve,
                cx,
            ))
    }

    fn submit_shelve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Dialog(Dialog::Shelve(form))) = &self.overlay else {
            return;
        };
        if !self.daily_can_write() || self.active_worktree() != Some(&form.target) {
            return;
        }
        let input = form.name_input.read(cx);
        if input.is_composing() {
            return;
        }
        let action = ShelfAction::Shelve {
            target: form.target.clone(),
            name: input.text().to_owned(),
            paths: form.paths.clone(),
            keep_local: form.keep_local,
        };
        self.close_overlay(window, cx);
        self.dispatch_shelf(action, cx);
    }

    pub(super) fn unshelve_dialog(&self, dialog: &UnshelveDialog, cx: &mut Context<Self>) -> Div {
        let enabled =
            self.daily_can_write() && self.active_worktree() == Some(dialog.snapshot.worktree());
        let snapshot = dialog.snapshot.clone();
        let entry = dialog.entry.clone();
        let paths = dialog.paths.clone();
        let partial = paths.len() != dialog.entry.files.len();
        let keep_entry = partial || dialog.keep_entry;
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr(
                "从 Shelf 恢复改动（Unshelve）",
                "Unshelve Changes",
            )))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&dialog.snapshot.worktree().root)
                    .display()
                    .to_string(),
            ))
            .child(review_detail(
                tr("Shelf 条目", "Shelf Entry"),
                dialog.entry.name.clone(),
            ))
            .child(review_detail(
                tr("本次恢复", "Restore files"),
                if is_zh() {
                    format!("{} 个文件", paths.len())
                } else {
                    format!("{} files", paths.len())
                },
            ))
            .child(
                div()
                    .id("unshelve-paths")
                    .max_h(px(120.))
                    .overflow_y_scroll()
                    .children(paths.iter().map(|p| elide(p.display().to_string()))),
            )
            .when(partial, |d| {
                d.child(div().text_color(rgb(theme().muted)).child(tr(
                    "部分恢复将保留完整 Shelf 条目。",
                    "Restoring part of a shelf keeps the full entry.",
                )))
            })
            .when(!partial, |d| {
                d.child(
                    div()
                        .id("unshelve-keep-entry")
                        .role(Role::CheckBox)
                        .aria_label(tr("恢复后保留条目", "Keep shelf entry"))
                        .aria_toggled(if keep_entry {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                        .tab_index(0)
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .rounded(px(4.))
                        .px(px(4.))
                        .py(px(3.))
                        .hover(|r| r.bg(rgb(theme().hover)))
                        .child(check_indicator(keep_entry))
                        .child(tr(
                            "恢复成功后仍保留此 Shelf 条目",
                            "Keep this shelf entry after restoring",
                        ))
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(Overlay::Dialog(Dialog::Unshelve(dialog))) =
                                &mut view.overlay
                            {
                                dialog.keep_entry = !dialog.keep_entry;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-unshelve", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        command_button(
                            "confirm-unshelve",
                            tr("确认恢复", "Unshelve"),
                            true,
                            enabled,
                        )
                        .when(enabled, |btn| {
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.close_overlay(window, cx);
                                view.dispatch_shelf(
                                    ShelfAction::UnshelveFiles {
                                        paths: paths.clone(),
                                        snapshot: snapshot.clone(),
                                        entry: entry.clone(),
                                        keep_entry,
                                    },
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn delete_shelf_dialog(
        &self,
        dialog: &DeleteShelfDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled =
            self.daily_can_write() && self.active_worktree() == Some(dialog.snapshot.worktree());
        let snapshot = dialog.snapshot.clone();
        let entry = dialog.entry.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr("删除 Shelf 条目", "Delete Shelf Entry")))
            .child(review_detail(
                tr("Shelf 条目", "Shelf Entry"),
                dialog.entry.name.clone(),
            ))
            .child(div().text_color(rgb(theme().muted)).child(tr(
                "删除后该 Shelf 补丁将永久移除，不可撤销。",
                "This shelf patch will be permanently removed and cannot be undone.",
            )))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-delete-shelf", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        danger_button(
                            "confirm-delete-shelf",
                            tr("删除 Shelf", "Delete Shelf"),
                            enabled,
                        )
                        .when(enabled, |btn| {
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.close_overlay(window, cx);
                                view.dispatch_shelf(
                                    ShelfAction::Delete {
                                        snapshot: snapshot.clone(),
                                        entry: entry.clone(),
                                    },
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
    }
}
