use std::ffi::OsString;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::time::Duration;

use githalo::git;
use githalo::i18n::{is_zh, tr};
use githalo::repo_admin::{
    LinkedWorktreeInfo, WorktreeMetrics, WorktreeOpState, WorktreeSyncStrategy,
};
use githalo::workspace::{Action, RepoOpAction, RepoOpPreview, WorktreeId};
use githalo::worktree::WorktreeTarget;
use gpui::{
    AnyElement, ClipboardItem, Context, Div, Entity, Focusable, FontWeight, PathPromptOptions,
    Pixels, Role, ScrollStrategy, SharedString, Toggled, UniformListScrollHandle, Window, div,
    prelude::*, px, rems, rgb,
};

use super::components::*;
use super::daily::check_indicator;
use super::file_viewer::reveal_in_file_manager;
use super::operations::review_detail;
use super::overlay::{
    Dialog, MenuKind, Overlay, PendingDirtyAction, dialog_heading, menu_item, menu_rule,
};
use super::{Confirm, DesktopView, TextField, abbreviate_home_path, text_field};

pub(super) struct WorktreesUi {
    owner_id: Option<WorktreeId>,
    scroll: UniformListScrollHandle,
    filter_input: Entity<TextField>,
}

impl WorktreesUi {
    pub(super) fn new(cx: &mut Context<DesktopView>) -> Self {
        let filter_input = cx.new(|cx| {
            TextField::search(tr("筛选分支或工作树目录…", "Filter branch or folder…"), cx)
        });
        cx.subscribe(&filter_input, |view, _, _: &text_field::Changed, cx| {
            view.worktrees_ui
                .scroll
                .scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        })
        .detach();
        Self {
            owner_id: None,
            scroll: UniformListScrollHandle::new(),
            filter_input,
        }
    }

    pub(super) fn refresh_placeholder(&self, cx: &mut Context<DesktopView>) {
        self.filter_input.update(cx, |field, cx| {
            field.set_placeholder(tr("筛选分支或工作树目录…", "Filter branch or folder…"), cx);
        });
    }
}

pub(super) struct CreateWorktreeForm {
    pub(super) target: WorktreeTarget,
    pub(super) path_input: Entity<TextField>,
    pub(super) new_branch_input: Entity<TextField>,
    pub(super) start_ref_input: Entity<TextField>,
    pub(super) auto_suggested_path: String,
    pub(super) switch_after: bool,
    pub(super) register_in_board: bool,
    pub(super) error: Option<SharedString>,
}

pub(super) struct RemoveWorktreeDialog {
    pub(super) target: WorktreeTarget,
    pub(super) worktree: LinkedWorktreeInfo,
    pub(super) local_changes: Option<git::LocalChangesCount>,
    pub(super) force_remove: bool,
    pub(super) delete_branch: bool,
    pub(super) force_delete_branch: bool,
}

pub(super) struct SyncWorktreeDialog {
    pub(super) target: WorktreeTarget,
    pub(super) base_ref: Option<OsString>,
    pub(super) base_oid: Option<String>,
    pub(super) main_base_ref: Option<OsString>,
    pub(super) main_base_oid: Option<String>,
    pub(super) loaded_preview_id: u64,
    pub(super) strategy: WorktreeSyncStrategy,
    pub(super) autostash: bool,
}

impl DesktopView {
    pub(super) fn sync_worktrees_view(&mut self, cx: &mut Context<Self>) {
        if self.worktrees_ui.owner_id != self.workspace.selected {
            self.worktrees_ui.owner_id = self.workspace.selected;
            self.worktrees_ui.scroll = UniformListScrollHandle::new();
            self.worktrees_ui.filter_input.update(cx, TextField::reset);
        }
    }

    pub(super) fn worktrees_panel(&self, cx: &mut Context<Self>) -> Div {
        let Some(owner) = self.workspace.owner_target() else {
            return empty(tr(
                "选择仓库后查看关联工作树",
                "Select a repository to view worktrees",
            ));
        };
        let state = &self.workspace.repo_ops;
        let active_root = self.active_worktree().map(|t| t.root.clone());
        let writable = self.daily_can_write() && !state.admin_busy;

        let worktrees = state
            .worktrees
            .as_ref()
            .filter(|(t, _)| t.id == owner.id)
            .map(|(_, list)| list.as_slice());

        let main_branch_label = worktrees
            .and_then(|list| list.iter().find(|w| w.is_main))
            .map(worktree_display_branch)
            .unwrap_or_else(|| tr("主工作树", "main").to_owned());

        let total_count = worktrees.map_or(0, |list| list.len());
        let linked_count = worktrees.map_or(0, |list| list.iter().filter(|w| !w.is_main).count());
        let prunable_count = worktrees.map_or(0, |list| {
            list.iter().filter(|w| w.prunable.is_some()).count()
        });

        let raw_query = self
            .worktrees_ui
            .filter_input
            .read(cx)
            .text()
            .trim()
            .to_owned();
        let show_filter = total_count >= 5 || !raw_query.is_empty();
        let tokens: Vec<String> = raw_query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();

        let filtered: Vec<LinkedWorktreeInfo> = worktrees
            .unwrap_or(&[])
            .iter()
            .filter(|wt| {
                if tokens.is_empty() {
                    return true;
                }
                let branch = worktree_display_branch(wt).to_lowercase();
                let path_text = wt.path.to_string_lossy().to_lowercase();
                tokens
                    .iter()
                    .all(|tok| branch.contains(tok) || path_text.contains(tok))
            })
            .cloned()
            .collect();

        let list_view: AnyElement = match worktrees {
            Some(_) if !filtered.is_empty() => {
                let items = filtered;
                let count = items.len();
                let metrics = state.worktree_metrics.clone();
                let active_path = active_root.clone();
                let main_branch = main_branch_label.clone();
                let list_h = gpui::uniform_list(
                    "worktrees-panel-list",
                    count,
                    cx.processor(move |_view, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|idx| {
                                let wt = items.get(idx)?;
                                let wt_metrics = metrics.get(&wt.path);
                                Some(render_worktree_row(
                                    idx,
                                    wt,
                                    wt_metrics,
                                    active_path.as_deref() == Some(wt.path.as_path()),
                                    writable,
                                    &main_branch,
                                    cx,
                                ))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.worktrees_ui.scroll)
                .flex_1()
                .min_h_0()
                .px(px(6.))
                .py(px(5.));

                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(list_h)
                    .when(linked_count == 0 && tokens.is_empty(), |col| {
                        col.child(
                            div()
                                .mx(px(8.))
                                .mb(px(8.))
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(rgb(theme().card))
                                .border_1()
                                .border_color(rgb(theme().border))
                                .text_size(rems(0.73))
                                .line_height(rems(1.18))
                                .text_color(rgb(theme().muted))
                                .child(tr(
                                    "当前仅有主工作树。通过外部工具或「新建…」创建的关联工作树会自动出现在这里，点击即可无感切入审查代码与提交。",
                                    "Only the main worktree exists. Linked worktrees created by external tools or via New… appear here for instant review and commit.",
                                )),
                        )
                    })
                    .into_any_element()
            }
            Some(_) if !tokens.is_empty() => {
                empty(tr("没有匹配的工作树", "No matching worktrees")).into_any_element()
            }
            Some(_) => empty(tr("暂无工作树记录", "No worktrees found")).into_any_element(),
            None if state.worktrees_loading => {
                empty(tr("正在读取关联工作树…", "Loading worktrees…")).into_any_element()
            }
            None => {
                empty(tr("暂未读取到工作树列表", "Worktree list unavailable")).into_any_element()
            }
        };

        let reload_target = owner.clone();
        let prune_target = owner.clone();
        let active_linked_name = self
            .workspace
            .active_linked
            .as_ref()
            .filter(|w| Some(w.owner_id) == self.workspace.selected)
            .map(|w| w.name.clone());

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .h(gpui::rems(2.5))
                    .px(px(9.))
                    .gap(px(5.))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(rgb(theme().border))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Worktree"))
                            .when(total_count > 0, |row| {
                                row.child(pill(
                                    total_count.to_string(),
                                    theme().chrome,
                                    theme().border,
                                    theme().muted,
                                ))
                            }),
                    )
                    .child(
                        icon_button(
                            "reload-worktrees",
                            Icon::Reload,
                            tr("刷新工作树列表", "Reload worktrees"),
                        )
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.dispatch_repo_op(
                                RepoOpAction::LoadWorktrees {
                                    target: reload_target.clone(),
                                },
                                cx,
                            );
                        })),
                    )
                    .child(
                        command_button("new-worktree-panel", tr("新建…", "New…"), true, writable)
                            .h(px(23.))
                            .px(px(8.))
                            .text_size(rems(0.74))
                            .when(writable, |btn| {
                                btn.on_click(cx.listener(|v, _, w, cx| {
                                    v.open_create_worktree_dialog(None, w, cx);
                                }))
                            }),
                    ),
            )
            .when_some(active_linked_name, |col, linked_name| {
                col.child(
                    div()
                        .px(px(9.))
                        .py(px(5.))
                        .bg(rgb(theme().brand_bg))
                        .border_b_1()
                        .border_color(rgb(theme().brand_border))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(icon(Icon::Branch, theme().brand_text))
                        .child(
                            elide(if is_zh() {
                                format!("当前切入：{linked_name}")
                            } else {
                                format!("Active: {linked_name}")
                            })
                            .flex_1()
                            .text_size(rems(0.73))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme().brand_text)),
                        )
                        .child(
                            command_button(
                                "back-to-main-wt",
                                tr("回主工作树", "Back to Main"),
                                false,
                                true,
                            )
                            .h(px(20.))
                            .px(px(6.))
                            .text_size(rems(0.68))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.select_linked_worktree(None, false, w, cx);
                            })),
                        ),
                )
            })
            .when(prunable_count > 0, |col| {
                col.child(
                    div()
                        .px(px(9.))
                        .py(px(5.))
                        .bg(rgb(theme().warn_bg))
                        .border_b_1()
                        .border_color(rgb(theme().warn_border))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            elide(if is_zh() {
                                format!("发现 {prunable_count} 条已失效工作树记录")
                            } else {
                                format!("{prunable_count} stale prunable worktree(s)")
                            })
                            .flex_1()
                            .text_size(rems(0.73))
                            .text_color(rgb(theme().warning)),
                        )
                        .child(
                            command_button(
                                "prune-worktrees-banner",
                                tr("清理", "Prune"),
                                false,
                                writable,
                            )
                            .h(px(20.))
                            .px(px(7.))
                            .text_size(rems(0.68))
                            .when(writable, |btn| {
                                btn.on_click(cx.listener(move |v, _, _, cx| {
                                    v.dispatch_repo_op(
                                        RepoOpAction::PruneLinkedWorktrees {
                                            target: prune_target.clone(),
                                        },
                                        cx,
                                    );
                                }))
                            }),
                        ),
                )
            })
            .when(show_filter, |col| {
                col.child(
                    div()
                        .px(px(8.))
                        .py(px(5.))
                        .border_b_1()
                        .border_color(rgb(theme().border))
                        .child(self.worktrees_ui.filter_input.clone()),
                )
            })
            .child(list_view)
    }

    pub(super) fn worktree_item_menu_items(
        &self,
        wt: &LinkedWorktreeInfo,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(owner) = self.workspace.owner_target() else {
            return Vec::new();
        };
        let is_active = self.active_worktree().is_some_and(|t| t.root == wt.path);
        let is_prunable = wt.prunable.is_some();
        let is_locked = wt.locked.is_some();
        let writable = self.daily_can_write() && !self.workspace.repo_ops.admin_busy;
        let registered = self
            .workspace
            .repos
            .iter()
            .any(|r| r.target.root == wt.path);

        let metrics = self.workspace.repo_ops.worktree_metrics.get(&wt.path);
        let has_conflicts = metrics
            .and_then(|m| m.local_changes)
            .is_some_and(|c| c.has_conflicts);
        let is_conflicted_or_busy = metrics.and_then(|m| m.in_progress).is_some() || has_conflicts;
        let behind_main = metrics
            .and_then(|m| m.ahead_behind_main)
            .map_or(0, |(_, b)| b);
        let main_wt = self
            .workspace
            .repo_ops
            .worktrees
            .as_ref()
            .filter(|(t, _)| t.id == owner.id)
            .and_then(|(_, list)| list.iter().find(|w| w.is_main));
        let main_branch_name = main_wt
            .map(worktree_display_branch)
            .unwrap_or_else(|| tr("主工作树", "main").to_owned());

        let mut items = Vec::new();

        if !wt.bare && !is_prunable {
            if is_conflicted_or_busy {
                let resolve_path = wt.path.clone();
                items.push(menu_item(
                    "wt-menu-resolve",
                    tr(
                        "处理冲突 / 继续操作（Commit）…",
                        "Resolve Conflicts / Continue…",
                    ),
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.select_linked_worktree(Some(resolve_path.clone()), true, window, cx);
                    },
                ));
            }
            if !is_active {
                let switch_path = wt.path.clone();
                items.push(menu_item(
                    "wt-menu-switch",
                    tr("切换到此工作树", "Switch to This Worktree"),
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.select_linked_worktree(Some(switch_path.clone()), false, window, cx);
                    },
                ));
            }
            let commit_path = wt.path.clone();
            items.push(menu_item(
                "wt-menu-commit",
                tr("查看本地改动（Commit）", "View Local Changes (Commit)"),
                None,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.select_linked_worktree(Some(commit_path.clone()), true, window, cx);
                },
            ));

            if !wt.is_main && writable && !is_conflicted_or_busy && behind_main > 0 {
                let sync_path = wt.path.clone();
                let sync_label = if is_zh() {
                    format!("同步主工作树（拉平 {main_branch_name}，↓{behind_main}）…")
                } else {
                    format!("Sync with {main_branch_name} (↓{behind_main})…")
                };
                items.push(menu_item(
                    "wt-menu-sync-main",
                    sync_label,
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.open_sync_worktree_for(sync_path.clone(), window, cx);
                    },
                ));
            }

            if !wt.is_main
                && let Some(main_wt) = main_wt
                && let (Some(main_oid), Some(wt_oid)) =
                    (main_wt.head_oid.as_ref(), wt.head_oid.as_ref())
                && main_oid != wt_oid
            {
                let from_oid = main_oid.clone();
                let to_oid = wt_oid.clone();
                let main_label = format!(
                    "{} ({})",
                    tr("主工作树", "Main"),
                    worktree_display_branch(main_wt)
                );
                let wt_label = worktree_display_branch(wt);
                items.push(menu_item(
                    "wt-menu-compare-main",
                    tr("与主工作树对比差异…", "Compare with Main Worktree…"),
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.open_compare_revisions_labeled(
                            from_oid.clone(),
                            to_oid.clone(),
                            Some(main_label.clone()),
                            Some(wt_label.clone()),
                            window,
                            cx,
                        );
                    },
                ));
            }

            if writable
                && let Some(wt_branch) = wt.branch.as_ref()
                && self.workspace.active_branch() != Some(wt_branch.as_str())
            {
                let source_ref = OsString::from(format!("refs/heads/{wt_branch}"));
                let label = if is_zh() {
                    format!("合并 '{wt_branch}' 到当前工作树…")
                } else {
                    format!("Merge '{wt_branch}' into Active Worktree…")
                };
                items.push(menu_item(
                    "wt-menu-merge",
                    label,
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.open_merge_dialog(source_ref.clone(), window, cx);
                    },
                ));
            }
            items.push(menu_rule());
        }

        if !is_prunable {
            let term_path = wt.path.clone();
            items.push(menu_item(
                "wt-menu-terminal",
                tr("在终端中打开", "Open in Terminal"),
                None,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    if let Err(err) = open_in_terminal(&term_path) {
                        view.notice = Some(err);
                        cx.notify();
                    }
                },
            ));

            let reveal_path = wt.path.clone();
            items.push(menu_item(
                "wt-menu-reveal",
                if cfg!(target_os = "macos") {
                    tr("在 Finder 中显示", "Reveal in Finder")
                } else {
                    tr("在文件管理器中显示", "Reveal in File Manager")
                },
                None,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    if let Err(err) = reveal_in_file_manager(&reveal_path, cx) {
                        view.notice = Some(err);
                        cx.notify();
                    }
                },
            ));
        }

        let copy_path = githalo::platform::display_path(&wt.path)
            .to_string_lossy()
            .into_owned();
        items.push(menu_item(
            "wt-menu-copy-path",
            tr("复制路径", "Copy Path"),
            None,
            cx,
            move |view, _, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                view.close_overlay(window, cx);
            },
        ));

        if !wt.bare && !is_prunable && !registered {
            items.push(menu_rule());
            let pin_path = wt.path.clone();
            items.push(menu_item(
                "wt-menu-pin-board",
                tr("固定到左侧仓库列表", "Pin to Repository Board"),
                None,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.dispatch(
                        Action::AddRepo {
                            path: pin_path.clone(),
                            group: None,
                        },
                        cx,
                    );
                },
            ));
        }

        if !wt.is_main {
            items.push(menu_rule());
            if !is_prunable {
                let lock_target = owner.clone();
                let lock_path = wt.path.clone();
                items.push(menu_item(
                    "wt-menu-lock",
                    if is_locked {
                        tr("解锁工作树", "Unlock Worktree")
                    } else {
                        tr("锁定工作树", "Lock Worktree")
                    },
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        if !writable {
                            return;
                        }
                        let action = if is_locked {
                            RepoOpAction::UnlockLinkedWorktree {
                                target: lock_target.clone(),
                                path: lock_path.clone(),
                            }
                        } else {
                            RepoOpAction::LockLinkedWorktree {
                                target: lock_target.clone(),
                                path: lock_path.clone(),
                                reason: None,
                            }
                        };
                        view.dispatch_repo_op(action, cx);
                    },
                ));

                if !is_locked {
                    let wt_remove = wt.clone();
                    items.push(menu_item(
                        "wt-menu-remove",
                        tr("移除工作树…", "Remove Worktree…"),
                        None,
                        cx,
                        move |view, _, window, cx| {
                            view.close_overlay(window, cx);
                            if writable {
                                view.open_remove_worktree_dialog(wt_remove.clone(), window, cx);
                            }
                        },
                    ));
                }
            } else {
                let prune_target = owner;
                items.push(menu_item(
                    "wt-menu-prune",
                    tr("清理失效记录（Prune）", "Prune Stale Entry"),
                    None,
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        if writable {
                            view.dispatch_repo_op(
                                RepoOpAction::PruneLinkedWorktrees {
                                    target: prune_target.clone(),
                                },
                                cx,
                            );
                        }
                    },
                ));
            }
        }

        items
    }

    pub(super) fn open_create_worktree_dialog(
        &mut self,
        start_ref: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.workspace.owner_target() else {
            return;
        };
        if !self.daily_can_write() || self.workspace.repo_ops.admin_busy {
            return;
        }
        let initial_ref = start_ref.unwrap_or_else(|| "HEAD".to_owned());
        let initial_path = if initial_ref != "HEAD" {
            suggest_worktree_path(&owner.root, &initial_ref)
        } else {
            String::new()
        };
        let path_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "新关联工作树目录路径（绝对路径）",
                    "New linked worktree directory (absolute path)",
                ),
                initial_path.clone(),
                false,
                cx,
            )
        });
        let new_branch_input = cx.new(|cx| {
            TextField::new(
                tr("可选：新建分支名（-b）", "Optional: new branch (-b)"),
                String::new(),
                false,
                cx,
            )
        });
        let start_ref_input = cx.new(|cx| {
            TextField::new(
                tr("检出分支或起点引用", "Branch or start ref"),
                initial_ref,
                false,
                cx,
            )
        });

        let owner_root = owner.root.clone();
        cx.subscribe(
            &new_branch_input,
            move |view, field, _: &text_field::Changed, cx| {
                let branch_text = field.read(cx).text().trim().to_owned();
                if let Some(Overlay::Dialog(Dialog::CreateWorktree(form))) = &mut view.overlay {
                    let current_path = form.path_input.read(cx).text().trim().to_owned();
                    if current_path.is_empty() || current_path == form.auto_suggested_path {
                        let next_path = suggest_worktree_path(&owner_root, &branch_text);
                        form.auto_suggested_path = next_path.clone();
                        form.path_input
                            .update(cx, |input, cx| input.set_text(next_path, cx));
                    }
                }
            },
        )
        .detach();

        let branch_focus = new_branch_input.clone();
        self.open_confirmation(
            Dialog::CreateWorktree(CreateWorktreeForm {
                target: owner,
                path_input,
                new_branch_input,
                start_ref_input,
                auto_suggested_path: initial_path,
                switch_after: true,
                register_in_board: false,
                error: None,
            }),
            window,
            cx,
        );
        branch_focus.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn create_worktree_dialog(
        &self,
        form: &CreateWorktreeForm,
        cx: &mut Context<Self>,
    ) -> Div {
        let writable = self.daily_can_write()
            && !self.workspace.repo_ops.admin_busy
            && self.workspace.owner_target().as_ref() == Some(&form.target);
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(|view, _: &Confirm, window, cx| {
                view.submit_create_worktree(window, cx);
            }))
            .child(dialog_heading(tr(
                "新建关联工作树（Git Worktree）",
                "Create Linked Worktree",
            )))
            .child(
                div()
                    .text_size(rems(0.75))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme().muted))
                    .child(tr(
                        "新分支名称（留空则直接检出起点）",
                        "New branch name (optional)",
                    )),
            )
            .child(form.new_branch_input.clone())
            .child(
                div()
                    .text_size(rems(0.75))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme().muted))
                    .child(tr("目录路径", "Worktree directory")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(form.path_input.clone()))
                    .child(
                        command_button(
                            "pick-worktree-dir",
                            tr("选择目录…", "Browse…"),
                            false,
                            writable,
                        )
                        .when(writable, |btn| {
                            btn.on_click(cx.listener(|view, _, _, cx| {
                                view.pick_create_worktree_directory(cx);
                            }))
                        }),
                    ),
            )
            .child(
                div()
                    .text_size(rems(0.75))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme().muted))
                    .child(tr("检出分支或起始引用", "Branch or start ref")),
            )
            .child(form.start_ref_input.clone())
            .child(
                div()
                    .id("wt-switch-after-toggle")
                    .role(Role::CheckBox)
                    .aria_label(tr(
                        "创建后立即切换到此工作树",
                        "Switch to new worktree immediately",
                    ))
                    .aria_toggled(if form.switch_after {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(check_indicator(form.switch_after))
                    .child(tr(
                        "创建后立即切换到此工作树",
                        "Switch to new worktree after creation",
                    ))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(Overlay::Dialog(Dialog::CreateWorktree(form))) =
                            &mut view.overlay
                        {
                            form.switch_after = !form.switch_after;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .id("wt-pin-board-toggle")
                    .role(Role::CheckBox)
                    .aria_label(tr("同时固定到左侧仓库列表", "Pin to repository board"))
                    .aria_toggled(if form.register_in_board {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(check_indicator(form.register_in_board))
                    .child(tr(
                        "同时固定到左侧仓库列表",
                        "Pin to repository board automatically",
                    ))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(Overlay::Dialog(Dialog::CreateWorktree(form))) =
                            &mut view.overlay
                        {
                            form.register_in_board = !form.register_in_board;
                            cx.notify();
                        }
                    })),
            )
            .children(
                form.error
                    .clone()
                    .map(|err| div().text_color(rgb(theme().error)).child(err)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-create-wt", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        command_button(
                            "confirm-create-wt",
                            tr("创建工作树", "Create Worktree"),
                            true,
                            writable,
                        )
                        .when(writable, |btn| {
                            btn.on_click(cx.listener(|view, _, window, cx| {
                                view.submit_create_worktree(window, cx);
                            }))
                        }),
                    ),
            )
    }

    fn pick_create_worktree_directory(&mut self, cx: &mut Context<Self>) {
        if self.path_prompt_open {
            return;
        }
        self.path_prompt_open = true;
        self.suppress_activation_reload(Duration::from_secs(2));
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("选择关联工作树存放目录", "Select directory for worktree").into()),
        });
        cx.spawn(async move |view, cx| {
            let result = prompt.await;
            let _ = view.update(cx, |view, cx| {
                view.path_prompt_open = false;
                view.suppress_activation_reload(Duration::from_millis(1500));
                if let Ok(Ok(Some(paths))) = result
                    && let Some(picked) = paths.into_iter().next()
                    && let Some(Overlay::Dialog(Dialog::CreateWorktree(form))) = &mut view.overlay
                {
                    let branch = form.new_branch_input.read(cx).text().trim().to_owned();
                    let start = form.start_ref_input.read(cx).text().trim().to_owned();
                    let final_path = if picked.is_dir()
                        && std::fs::read_dir(&picked)
                            .ok()
                            .is_some_and(|mut it| it.next().is_some())
                    {
                        let suffix_src = if !branch.is_empty() {
                            branch
                        } else if !start.is_empty() && start != "HEAD" {
                            start
                        } else {
                            "worktree".to_owned()
                        };
                        let suffix = sanitize_branch_dir_suffix(&suffix_src);
                        let repo_name = form
                            .target
                            .root
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("repo");
                        let leaf = if suffix.is_empty() {
                            format!("{repo_name}-wt")
                        } else {
                            format!("{repo_name}-{suffix}")
                        };
                        picked.join(leaf)
                    } else {
                        picked
                    };
                    let text = githalo::platform::display_path(&final_path)
                        .to_string_lossy()
                        .into_owned();
                    form.path_input
                        .update(cx, |input, cx| input.set_text(text, cx));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_create_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daily_can_write() || self.workspace.repo_ops.admin_busy {
            return;
        }
        let owner_target = self.workspace.owner_target();
        let Some(Overlay::Dialog(Dialog::CreateWorktree(form))) = &mut self.overlay else {
            return;
        };
        if owner_target.as_ref() != Some(&form.target) {
            return;
        }
        if form.path_input.read(cx).is_composing()
            || form.new_branch_input.read(cx).is_composing()
            || form.start_ref_input.read(cx).is_composing()
        {
            return;
        }
        let path = githalo::platform::repository_path_input(form.path_input.read(cx).text());
        let new_branch = form.new_branch_input.read(cx).text().trim().to_owned();
        let start_ref = form.start_ref_input.read(cx).text().trim().to_owned();
        if path.is_empty() || start_ref.is_empty() {
            form.error = Some(
                tr(
                    "请填写新工作树路径和起始引用",
                    "Enter a worktree path and branch/start ref",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let path = PathBuf::from(path);
        let target = form.target.clone();
        let register = form.register_in_board;
        let switch_after = form.switch_after;
        self.close_overlay(window, cx);
        self.dispatch_repo_op(
            RepoOpAction::AddLinkedWorktree {
                target,
                path,
                new_branch: (!new_branch.is_empty()).then_some(new_branch),
                commit_or_branch: start_ref,
                register,
                switch_after,
            },
            cx,
        );
    }

    pub(super) fn open_remove_worktree_dialog(
        &mut self,
        wt: LinkedWorktreeInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self.workspace.owner_target() else {
            return;
        };
        if wt.is_main || wt.locked.is_some() {
            return;
        }
        let local_changes = self
            .workspace
            .repo_ops
            .worktree_metrics
            .get(&wt.path)
            .and_then(|m| m.local_changes);
        self.open_confirmation(
            Dialog::RemoveWorktree(RemoveWorktreeDialog {
                target: owner,
                worktree: wt,
                local_changes,
                force_remove: false,
                delete_branch: false,
                force_delete_branch: false,
            }),
            window,
            cx,
        );
    }

    pub(super) fn remove_worktree_dialog(
        &self,
        form: &RemoveWorktreeDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let writable = self.daily_can_write()
            && !self.workspace.repo_ops.admin_busy
            && self.workspace.owner_target().as_ref() == Some(&form.target);
        let wt = &form.worktree;
        let dirty_count = form.local_changes.map_or(0, |c| c.files);
        let show_force = dirty_count > 0 || wt.prunable.is_some();
        let branch_label = wt.branch.clone();

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr(
                "移除关联工作树？",
                "Remove linked worktree?",
            )))
            .child(review_detail(
                tr("目录", "Directory"),
                abbreviate_home_path(&wt.path.to_string_lossy()),
            ))
            .child(review_detail(
                tr("分支", "Branch"),
                worktree_display_branch(wt),
            ))
            .when(dirty_count > 0, |col| {
                col.child(
                    div()
                        .px(px(9.))
                        .py(px(6.))
                        .rounded(px(5.))
                        .bg(rgb(theme().warn_bg))
                        .border_1()
                        .border_color(rgb(theme().warn_border))
                        .text_size(rems(0.75))
                        .text_color(rgb(theme().warning))
                        .child(if is_zh() {
                            format!(
                                "此工作树包含 {dirty_count} 个未提交改动文件；不勾选「强制移除」时 Git 会拒绝删除。"
                            )
                        } else {
                            format!(
                                "This worktree has {dirty_count} uncommitted file(s); Git refuses removal unless forced."
                            )
                        }),
                )
            })
            .when_some(branch_label, |col, branch| {
                let delete_label = if is_zh() {
                    format!("同时删除本地分支 '{branch}'")
                } else {
                    format!("Also delete local branch '{branch}'")
                };
                col.child(
                    div()
                        .id("wt-remove-delete-branch")
                        .role(Role::CheckBox)
                        .aria_label(delete_label.clone())
                        .aria_toggled(if form.delete_branch {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                        .tab_index(0)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(check_indicator(form.delete_branch))
                        .child(elide(delete_label).flex_1())
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(Overlay::Dialog(Dialog::RemoveWorktree(form))) =
                                &mut view.overlay
                            {
                                form.delete_branch = !form.delete_branch;
                                if !form.delete_branch {
                                    form.force_delete_branch = false;
                                }
                                cx.notify();
                            }
                        })),
                )
                .when(form.delete_branch, |sub| {
                    sub.child(
                        div()
                            .id("wt-remove-force-branch")
                            .role(Role::CheckBox)
                            .aria_label(tr(
                                "强制删除未合并分支 (-D)",
                                "Force delete unmerged branch (-D)",
                            ))
                            .aria_toggled(if form.force_delete_branch {
                                Toggled::True
                            } else {
                                Toggled::False
                            })
                            .tab_index(0)
                            .pl(px(18.))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(rems(0.76))
                            .text_color(rgb(theme().muted))
                            .child(check_indicator(form.force_delete_branch))
                            .child(tr(
                                "强制删除未合并分支 (-D)",
                                "Force delete unmerged branch (-D)",
                            ))
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(Overlay::Dialog(Dialog::RemoveWorktree(form))) =
                                    &mut view.overlay
                                {
                                    form.force_delete_branch = !form.force_delete_branch;
                                    cx.notify();
                                }
                            })),
                    )
                })
            })
            .when(show_force, |col| {
                col.child(
                    div()
                        .id("wt-remove-force-dir")
                        .role(Role::CheckBox)
                        .aria_label(tr(
                            "强制移除（丢弃未提交改动 / --force）",
                            "Force remove (discard uncommitted changes)",
                        ))
                        .aria_toggled(if form.force_remove {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                        .tab_index(0)
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(rems(0.76))
                        .text_color(rgb(theme().error))
                        .child(check_indicator(form.force_remove))
                        .child(tr(
                            "强制移除（丢弃未提交改动 / --force）",
                            "Force remove (discard uncommitted changes)",
                        ))
                        .on_click(cx.listener(|view, _, _, cx| {
                            if let Some(Overlay::Dialog(Dialog::RemoveWorktree(form))) =
                                &mut view.overlay
                            {
                                form.force_remove = !form.force_remove;
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-remove-wt", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        danger_button(
                            "confirm-remove-wt",
                            tr("移除工作树", "Remove Worktree"),
                            writable,
                        )
                        .when(writable, |btn| {
                            let target = form.target.clone();
                            let path = wt.path.clone();
                            let force = form.force_remove;
                            let delete_branch = form
                                .delete_branch
                                .then(|| wt.branch.clone())
                                .flatten()
                                .map(|b| (b, form.force_delete_branch));
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.close_overlay(window, cx);
                                view.dispatch_repo_op(
                                    RepoOpAction::RemoveLinkedWorktree {
                                        target: target.clone(),
                                        path: path.clone(),
                                        force,
                                        delete_branch: delete_branch.clone(),
                                    },
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn sync_worktree_sync_dialog(&mut self, cx: &mut Context<Self>) {
        let state = &self.workspace.repo_ops;
        let preview_id = state.preview_id;
        let Some(RepoOpPreview::WorktreeSync(preview)) = &state.preview else {
            return;
        };
        let Some(Overlay::Dialog(Dialog::SyncWorktree(form))) = &mut self.overlay else {
            return;
        };
        if form.loaded_preview_id == preview_id
            || preview.worktree != form.target
            || (form.base_ref.is_some() && preview.base.reference != form.base_ref)
        {
            return;
        }
        form.loaded_preview_id = preview_id;
        form.strategy = preview.recommended;
        form.autostash = preview.local_changes.files > 0;
        cx.notify();
    }

    pub(super) fn open_sync_worktree_for(
        &mut self,
        wt_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() || self.workspace.repo_ops.admin_busy {
            return;
        }
        let canonical = wt_path.canonicalize().unwrap_or_else(|_| wt_path.clone());
        let switching = self.active_worktree().is_none_or(|t| t.root != canonical);
        if switching && self.file_viewer_ui.has_dirty_editors(cx) {
            self.open_confirmation(
                Dialog::UnsavedChanges(PendingDirtyAction::SyncWorktree { path: canonical }),
                window,
                cx,
            );
            return;
        }
        self.force_open_sync_worktree_for(canonical, window, cx);
    }

    pub(super) fn force_open_sync_worktree_for(
        &mut self,
        wt_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() || self.workspace.repo_ops.admin_busy {
            return;
        }
        let Some(owner) = self.workspace.owner_target() else {
            return;
        };
        let canonical = wt_path.canonicalize().unwrap_or(wt_path);
        if self.active_worktree().is_none_or(|t| t.root != canonical) {
            self.force_select_linked_worktree(Some(canonical.clone()), false, window, cx);
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        if target.root != canonical {
            return;
        }
        let main_wt = self
            .workspace
            .repo_ops
            .worktrees
            .as_ref()
            .filter(|(t, _)| t.id == owner.id)
            .and_then(|(_, list)| list.iter().find(|w| w.is_main));
        let main_base_ref = main_wt
            .and_then(|w| w.branch.as_deref())
            .map(|b| OsString::from(format!("refs/heads/{b}")));
        let main_base_oid = main_wt.and_then(|w| w.head_oid.clone());
        let base_ref = main_base_ref.clone();
        let base_oid = main_base_oid.clone();

        self.open_confirmation(
            Dialog::SyncWorktree(SyncWorktreeDialog {
                target: target.clone(),
                base_ref: base_ref.clone(),
                base_oid: base_oid.clone(),
                main_base_ref: main_base_ref.clone(),
                main_base_oid: main_base_oid.clone(),
                loaded_preview_id: 0,
                strategy: WorktreeSyncStrategy::Rebase,
                autostash: false,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(
            RepoOpAction::PrepareWorktreeSync {
                target,
                base_ref,
                base_oid,
                main_base_ref,
                main_base_oid,
            },
            cx,
        );
    }

    pub(super) fn sync_worktree_dialog(
        &self,
        form: &SyncWorktreeDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let current = self.active_worktree() == Some(&form.target);
        let preview = match &state.preview {
            Some(RepoOpPreview::WorktreeSync(p))
                if current
                    && p.worktree == form.target
                    && (form.base_ref.is_none() || p.base.reference == form.base_ref) =>
            {
                Some(p)
            }
            _ => None,
        };
        let preview_id = state.preview_id;
        let strategy = form.strategy;
        let autostash = form.autostash;
        let ready = preview.is_some_and(|p| p.behind_count > 0) && self.daily_can_write();

        let body = match preview {
            Some(preview) => {
                let mut col = div().flex().flex_col().gap(px(9.)).child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(pill(
                            preview.base.display.clone(),
                            theme().success_bg,
                            theme().success_border,
                            theme().success,
                        ))
                        .child(div().text_color(rgb(theme().subtle)).child("→"))
                        .child(pill(
                            preview.target_branch_display.clone(),
                            theme().accent_bg,
                            theme().accent_border,
                            theme().link,
                        ))
                        .when(preview.behind_count > 0, |row| {
                            row.child(pill(
                                if is_zh() {
                                    format!("落后 {} 提交", preview.behind_count)
                                } else {
                                    format!("{} behind", preview.behind_count)
                                },
                                theme().accent_bg,
                                theme().accent_border,
                                theme().link,
                            ))
                        })
                        .when(preview.ahead_count > 0, |row| {
                            row.child(pill(
                                if is_zh() {
                                    format!("领先 {} 提交", preview.ahead_count)
                                } else {
                                    format!("{} ahead", preview.ahead_count)
                                },
                                theme().chrome,
                                theme().border,
                                theme().muted,
                            ))
                        }),
                );

                if let Some(alt) = preview.alternate_base.as_ref() {
                    let alt_ref = alt.reference.clone();
                    let alt_oid = alt.oid.clone();
                    let target = preview.worktree.clone();
                    let main_base_ref = form.main_base_ref.clone();
                    let main_base_oid = form.main_base_oid.clone();
                    let banner_text = if alt.is_remote {
                        if is_zh() {
                            format!("远端基准 {} 有更近提交，可切换同步基准", alt.display)
                        } else {
                            format!("{} is ahead of local base", alt.display)
                        }
                    } else if is_zh() {
                        format!(
                            "当前以远端 {} 为基准，可切回主工作树 {}",
                            preview.base.display, alt.display
                        )
                    } else {
                        format!(
                            "Syncing against {}; switch back to {}",
                            preview.base.display, alt.display
                        )
                    };
                    let btn_label = if is_zh() {
                        format!("改用 {}", alt.display)
                    } else {
                        format!("Use {}", alt.display)
                    };
                    col = col.child(
                        div()
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(5.))
                            .bg(rgb(theme().panel))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                elide(banner_text)
                                    .flex_1()
                                    .text_size(rems(0.73))
                                    .text_color(rgb(theme().muted)),
                            )
                            .child(
                                command_button("wt-sync-switch-base", btn_label, false, true)
                                    .h(px(21.))
                                    .px(px(7.))
                                    .text_size(rems(0.69))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(Overlay::Dialog(Dialog::SyncWorktree(f))) =
                                            &mut view.overlay
                                        {
                                            f.base_ref = alt_ref.clone();
                                            f.base_oid = Some(alt_oid.clone());
                                            f.loaded_preview_id = 0;
                                        }
                                        view.dispatch_repo_op(
                                            RepoOpAction::PrepareWorktreeSync {
                                                target: target.clone(),
                                                base_ref: alt_ref.clone(),
                                                base_oid: Some(alt_oid.clone()),
                                                main_base_ref: main_base_ref.clone(),
                                                main_base_oid: main_base_oid.clone(),
                                            },
                                            cx,
                                        );
                                    })),
                            ),
                    );
                }

                if preview.behind_count == 0 {
                    col = col.child(
                        div()
                            .p(px(9.))
                            .rounded(px(6.))
                            .bg(rgb(theme().success_bg))
                            .border_1()
                            .border_color(rgb(theme().success_border))
                            .text_size(rems(0.76))
                            .text_color(rgb(theme().success))
                            .child(if is_zh() {
                                format!(
                                    "当前分支已包含 {} 的全部最新提交，无需拉平。",
                                    preview.base.display
                                )
                            } else {
                                format!(
                                    "This worktree is already up to date with {}.",
                                    preview.base.display
                                )
                            }),
                    );
                } else {
                    let preview_header =
                        if preview.behind_count > preview.incoming_commits.len() as u64 {
                            if is_zh() {
                                format!(
                                    "待拉入提交（共 {} 条，仅显示最新 {} 条）",
                                    preview.behind_count,
                                    preview.incoming_commits.len()
                                )
                            } else {
                                format!(
                                    "Incoming commits ({} total, showing latest {})",
                                    preview.behind_count,
                                    preview.incoming_commits.len()
                                )
                            }
                        } else if is_zh() {
                            format!("待拉入提交（{} 条）", preview.behind_count)
                        } else {
                            format!("Incoming commits ({})", preview.behind_count)
                        };

                    col = col.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().muted))
                                    .child(preview_header),
                            )
                            .child(
                                div()
                                    .id("wt-sync-commit-preview")
                                    .max_h((viewport_height * 0.22).clamp(px(72.), px(168.)))
                                    .overflow_y_scroll()
                                    .rounded(px(5.))
                                    .bg(rgb(theme().panel))
                                    .border_1()
                                    .border_color(rgb(theme().border))
                                    .p(px(6.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .children(preview.incoming_commits.iter().map(|c| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(7.))
                                            .text_size(px(11.5))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(rgb(theme().link))
                                                    .child(short_oid(&c.oid).to_owned()),
                                            )
                                            .child(elide(c.subject.clone()).flex_1())
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(theme().subtle))
                                                    .child(c.author.clone()),
                                            )
                                    })),
                            ),
                    );

                    let strategy_card =
                        |id: &'static str,
                         item: WorktreeSyncStrategy,
                         title: String,
                         desc: String,
                         recommended: bool| {
                            let selected = strategy == item;
                            div()
                                .id(id)
                                .role(Role::Button)
                                .aria_selected(selected)
                                .tab_index(0)
                                .px(px(9.))
                                .py(px(7.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(if selected {
                                    theme().active_border
                                } else {
                                    theme().border
                                }))
                                .bg(rgb(if selected {
                                    theme().accent_bg
                                } else {
                                    theme().panel
                                }))
                                .hover(|s| s.bg(rgb(theme().hover)))
                                .flex()
                                .flex_col()
                                .gap(px(2.5))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_size(rems(0.78))
                                                .child(title),
                                        )
                                        .when(recommended, |row| {
                                            row.child(pill(
                                                tr("推荐", "Recommended"),
                                                theme().success_bg,
                                                theme().success_border,
                                                theme().success,
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(rems(0.72))
                                        .line_height(rems(1.1))
                                        .text_color(rgb(theme().muted))
                                        .child(desc),
                                )
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if let Some(Overlay::Dialog(Dialog::SyncWorktree(form))) =
                                        &mut view.overlay
                                    {
                                        form.strategy = item;
                                        cx.notify();
                                    }
                                }))
                        };

                    let base_name = &preview.base.display;
                    let mut strategies_box = div().flex().flex_col().gap(px(5.)).child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(theme().muted))
                            .child(tr("拉平策略：", "Sync Strategy:")),
                    );
                    if preview.ahead_count == 0 {
                        strategies_box = strategies_box
                            .child(strategy_card(
                                "wt-sync-strategy-ff",
                                WorktreeSyncStrategy::FastForward,
                                if is_zh() {
                                    format!("快进拉平至 {base_name}（Fast-Forward）")
                                } else {
                                    format!("Fast-forward to {base_name}")
                                },
                                tr(
                                    "当前分支没有独有提交，指针直接无损快进到基准提交，历史最干净。",
                                    "No local ahead commits; advances HEAD cleanly without merge commits.",
                                )
                                .to_owned(),
                                preview.recommended == WorktreeSyncStrategy::FastForward,
                            ))
                            .child(strategy_card(
                                "wt-sync-strategy-merge",
                                WorktreeSyncStrategy::Merge,
                                if is_zh() {
                                    format!("合并 {base_name} 进当前分支（Merge）")
                                } else {
                                    format!("Merge {base_name} into this branch")
                                },
                                tr(
                                    "按标准三方/默认合并拉平基准提交。",
                                    "Run a standard Git merge against the selected base.",
                                )
                                .to_owned(),
                                preview.recommended == WorktreeSyncStrategy::Merge,
                            ));
                    } else {
                        strategies_box = strategies_box
                            .child(strategy_card(
                                "wt-sync-strategy-rebase",
                                WorktreeSyncStrategy::Rebase,
                                if is_zh() {
                                    format!("变基重放到 {base_name}（Rebase）")
                                } else {
                                    format!("Rebase onto {base_name}")
                                },
                                if is_zh() {
                                    format!(
                                        "将当前分支独有的 {} 个提交重放到 {base_name} 之上，保持线性历史。",
                                        preview.ahead_count
                                    )
                                } else {
                                    format!(
                                        "Replay {} local commit(s) cleanly on top of {base_name}.",
                                        preview.ahead_count
                                    )
                                },
                                preview.recommended == WorktreeSyncStrategy::Rebase,
                            ))
                            .child(strategy_card(
                                "wt-sync-strategy-merge",
                                WorktreeSyncStrategy::Merge,
                                if is_zh() {
                                    format!("合并 {base_name} 进当前分支（Merge）")
                                } else {
                                    format!("Merge {base_name} into this branch")
                                },
                                tr(
                                    "生成合并提交拉平基准更新，不改写已有提交哈希（适合已推远端分支）。",
                                    "Create a merge commit without rewriting published history.",
                                )
                                .to_owned(),
                                preview.recommended == WorktreeSyncStrategy::Merge,
                            ));
                    }
                    col = col.child(strategies_box);

                    if strategy == WorktreeSyncStrategy::Rebase && preview.has_upstream {
                        col = col.child(
                            div()
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(5.))
                                .bg(rgb(theme().warn_bg))
                                .border_1()
                                .border_color(rgb(theme().warn_border))
                                .text_size(rems(0.72))
                                .line_height(rems(1.12))
                                .text_color(rgb(theme().warning))
                                .child(tr(
                                    "提示：当前分支已配置远程上游，Rebase 会改写本地提交哈希，后续推送需要使用「--force-with-lease」。",
                                    "Note: This branch tracks an upstream remote. Rebase rewrites commits, so future pushes require --force-with-lease.",
                                )),
                        );
                    }

                    if preview.local_changes.files > 0 {
                        if strategy == WorktreeSyncStrategy::Merge {
                            col = col.child(
                                div()
                                    .px(px(8.))
                                    .py(px(6.))
                                    .rounded(px(5.))
                                    .bg(rgb(theme().warn_bg))
                                    .border_1()
                                    .border_color(rgb(theme().warn_border))
                                    .text_size(rems(0.72))
                                    .line_height(rems(1.12))
                                    .text_color(rgb(theme().warning))
                                    .child(if is_zh() {
                                        format!(
                                            "当前工作树有 {} 个未提交改动；Merge 若与待拉入提交触及同一文件会安全中止，建议改用 Rebase / 快进（支持 --autostash）或先在 Commit 面板处理。",
                                            preview.local_changes.files
                                        )
                                    } else {
                                        format!(
                                            "{} uncommitted change(s) present; merge will safely abort if incoming commits touch the same files. Consider Rebase/FF with --autostash or committing first.",
                                            preview.local_changes.files
                                        )
                                    }),
                            );
                        } else {
                            col = col.child(
                                div()
                                    .id("wt-sync-autostash")
                                    .role(Role::CheckBox)
                                    .aria_label(tr(
                                        "自动暂存并在同步后恢复未提交改动（--autostash）",
                                        "Automatically stash and reapply uncommitted changes (--autostash)",
                                    ))
                                    .aria_toggled(if autostash {
                                        Toggled::True
                                    } else {
                                        Toggled::False
                                    })
                                    .tab_index(0)
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .rounded(px(5.))
                                    .px(px(6.))
                                    .py(px(5.))
                                    .bg(rgb(theme().panel))
                                    .border_1()
                                    .border_color(rgb(theme().border))
                                    .hover(|row| row.bg(rgb(theme().hover)))
                                    .child(check_indicator(autostash))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(rems(0.74))
                                            .child(if is_zh() {
                                                format!(
                                                    "自动暂存并在同步后恢复未提交改动（--autostash，{} 个文件）",
                                                    preview.local_changes.files
                                                )
                                            } else {
                                                format!(
                                                    "Auto-stash and reapply {} uncommitted file(s) (--autostash)",
                                                    preview.local_changes.files
                                                )
                                            }),
                                    )
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if let Some(Overlay::Dialog(Dialog::SyncWorktree(form))) =
                                            &mut view.overlay
                                        {
                                            form.autostash = !form.autostash;
                                            cx.notify();
                                        }
                                    })),
                            );
                        }
                    }

                    col = col.child(
                        div()
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(5.))
                            .bg(rgb(theme().chrome))
                            .text_size(rems(0.71))
                            .line_height(rems(1.12))
                            .text_color(rgb(theme().subtle))
                            .child(tr(
                                "隔离与冲突保障：同步仅在当前工作树目录中运行，不会影响主工作树；如发生冲突将自动切入 Commit 面板并打开冲突横幅（支持三方解冲突、跳过或随时 Abort 回滚）。",
                                "Isolation & Conflict Safety: Sync runs only in this worktree without affecting main. Any conflict switches directly to Commit with three-way resolution and full Abort recovery.",
                            )),
                    );
                }

                col
            }
            None => div().text_color(rgb(theme().subtle)).child(
                if state.preparing {
                    tr(
                        "正在计算提交差异并生成同步预览…",
                        "Calculating sync preview…",
                    )
                } else {
                    state.error.as_deref().unwrap_or(tr(
                        "预览已过期，请关闭并重新打开同步窗口",
                        "Preview stale; please reopen",
                    ))
                }
                .to_owned(),
            ),
        };

        let confirm_label = match strategy {
            WorktreeSyncStrategy::FastForward => tr("快进拉平", "Fast-Forward"),
            WorktreeSyncStrategy::Rebase => tr("开始 Rebase 同步", "Start Rebase Sync"),
            WorktreeSyncStrategy::Merge => tr("开始 Merge 同步", "Start Merge Sync"),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h_0()
            .child(dialog_heading(tr(
                "同步主工作树",
                "Sync with Main Worktree",
            )))
            .child(
                div()
                    .id("wt-sync-review-body")
                    .min_h_0()
                    .max_h(viewport_height - px(146.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(review_detail(
                        tr("目标工作树", "Target Worktree"),
                        githalo::platform::display_path(&form.target.root)
                            .display()
                            .to_string(),
                    ))
                    .child(body),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-sync-wt", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        command_button("confirm-sync-wt", confirm_label, true, ready).when(
                            ready,
                            |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.dispatch_repo_op(
                                        RepoOpAction::ExecuteWorktreeSync {
                                            preview_id,
                                            strategy,
                                            autostash,
                                        },
                                        cx,
                                    );
                                    view.dismiss_overlay_after_submit(window, cx);
                                }))
                            },
                        ),
                    ),
            )
    }
}

fn render_worktree_row(
    idx: usize,
    wt: &LinkedWorktreeInfo,
    metrics: Option<&WorktreeMetrics>,
    is_active: bool,
    writable: bool,
    main_branch: &str,
    cx: &mut Context<DesktopView>,
) -> AnyElement {
    let branch_label = worktree_display_branch(wt);
    let dir_name = wt
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| wt.path.display().to_string());
    let full_path = abbreviate_home_path(&wt.path.to_string_lossy());
    let is_prunable = wt.prunable.is_some();
    let is_locked = wt.locked.is_some();
    let clickable = !wt.bare && !is_prunable;

    let lead_icon = if wt.is_main {
        Icon::RepoBook
    } else {
        Icon::Branch
    };
    let icon_color = if is_prunable {
        theme().error
    } else if is_active {
        theme().brand_text
    } else {
        theme().muted
    };

    let dirty_count = metrics
        .and_then(|m| m.local_changes)
        .filter(|c| c.files > 0);
    let ahead_behind = metrics.and_then(|m| m.ahead_behind_main);
    let in_progress = metrics.and_then(|m| m.in_progress);
    let has_conflicts = dirty_count.is_some_and(|c| c.has_conflicts);

    let wt_for_click = wt.clone();
    let wt_for_menu = wt.clone();
    let wt_for_more = wt.clone();
    let click_has_dirty = dirty_count.is_some();

    let mut card = div()
        .id(("worktree-row", idx))
        .group("wt-row")
        .role(Role::ListItem)
        .aria_label(format!("{branch_label} · {dir_name}"))
        .aria_selected(is_active)
        .tab_index(0)
        .relative()
        .h(px(58.))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(if is_active {
            theme().active_border
        } else {
            theme().border
        }))
        .bg(rgb(if is_active {
            theme().active
        } else {
            theme().card
        }))
        .hover(move |s| {
            s.bg(rgb(if is_active {
                theme().active
            } else {
                theme().hover
            }))
        })
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(4.))
        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
            let tip = hovered.then(|| {
                if is_prunable {
                    if is_zh() {
                        format!("{full_path} · 工作树目录已丢失，可清理失效记录")
                    } else {
                        format!("{full_path} · Missing directory (prunable)")
                    }
                } else if is_active {
                    if is_zh() {
                        format!("{full_path} · 当前激活工作树")
                    } else {
                        format!("{full_path} · Active worktree")
                    }
                } else {
                    format!(
                        "{full_path} · {}",
                        tr("点击切换至此工作树", "Click to switch")
                    )
                }
            });
            view.set_hovered_hint(tip, cx);
        }))
        .on_aux_click(
            cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                if event.is_right_click() {
                    cx.stop_propagation();
                    view.open_menu(
                        MenuKind::WorktreeItem(wt_for_menu.clone()),
                        event.position(),
                        window,
                        cx,
                    );
                }
            }),
        );

    if is_active {
        card = card.child(selection_bar());
    }

    if clickable {
        let click_path = wt_for_click.path.clone();
        card = card.on_click(
            cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                let open_commit = event.click_count() >= 2 && click_has_dirty;
                view.select_linked_worktree(Some(click_path.clone()), open_commit, window, cx);
            }),
        );
    }

    let more_btn = icon_button(
        ("wt-more", idx),
        Icon::More,
        tr("工作树操作", "Worktree actions"),
    )
    .size(rems(1.25))
    .opacity(if is_active { 1. } else { 0. })
    .group_hover("wt-row", |s| s.opacity(1.))
    .on_click(
        cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
            cx.stop_propagation();
            view.open_menu(
                MenuKind::WorktreeItem(wt_for_more.clone()),
                event.position(),
                window,
                cx,
            );
        }),
    );

    let mut top_row = div()
        .flex()
        .items_center()
        .gap(px(5.))
        .min_w_0()
        .child(icon(lead_icon, icon_color))
        .child(
            elide(branch_label)
                .flex_1()
                .font_weight(if is_active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(rgb(if is_prunable {
                    theme().muted
                } else {
                    theme().text
                })),
        );

    if wt.is_main {
        top_row = top_row.child(pill(
            tr("主", "Main"),
            theme().accent_bg,
            theme().accent_border,
            theme().link,
        ));
    }
    if is_active {
        top_row = top_row.child(pill(
            tr("当前", "Active"),
            theme().brand_bg,
            theme().brand_border,
            theme().brand_text,
        ));
    }
    let op_badge = match (in_progress, has_conflicts) {
        (Some(WorktreeOpState::Rebase), true) => Some((
            tr("Rebase 冲突", "Rebase Conflict"),
            tr(
                "当前工作树正停在 Rebase 冲突中\n点击切入 Commit 面板解决冲突",
                "Rebase stopped with conflicts\nClick to resolve in Commit",
            ),
        )),
        (Some(WorktreeOpState::Rebase), false) => Some((
            tr("Rebase 中", "Rebasing"),
            tr(
                "当前工作树有未完成的 Rebase\n点击切入 Commit 面板继续或中止",
                "Rebase in progress\nClick to continue or abort",
            ),
        )),
        (Some(WorktreeOpState::Merge), true) => Some((
            tr("合并冲突", "Merge Conflict"),
            tr(
                "当前工作树存在合并冲突\n点击切入 Commit 面板解决冲突",
                "Merge stopped with conflicts\nClick to resolve in Commit",
            ),
        )),
        (Some(WorktreeOpState::Merge), false) => Some((
            tr("合并中", "Merging"),
            tr(
                "当前工作树有待完成的合并提交\n点击切入 Commit 面板完成或中止",
                "Merge ready to complete\nClick to complete or abort",
            ),
        )),
        (Some(WorktreeOpState::CherryPick), _) => Some((
            tr("摘取中", "Cherry-picking"),
            tr(
                "当前工作树有未完成的 Cherry-pick\n点击切入 Commit 面板继续或中止",
                "Cherry-pick in progress\nClick to continue or abort",
            ),
        )),
        (Some(WorktreeOpState::Revert), _) => Some((
            tr("还原中", "Reverting"),
            tr(
                "当前工作树有未完成的 Revert\n点击切入 Commit 面板继续或中止",
                "Revert in progress\nClick to continue or abort",
            ),
        )),
        (None, true) => Some((
            tr("冲突中", "Conflicts"),
            tr(
                "当前工作树存在未解决冲突\n点击切入 Commit 面板解决冲突",
                "Unresolved conflicts in working tree\nClick to resolve in Commit",
            ),
        )),
        (None, false) => None,
    };
    if let Some((op_label, op_tip)) = op_badge {
        let conflict_path = wt.path.clone();
        top_row = top_row.child(
            div()
                .id(("wt-conflict-badge", idx))
                .flex_shrink_0()
                .tooltip(tooltip(op_tip.to_owned()))
                .when(clickable, |badge| {
                    badge
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.select_linked_worktree(
                                Some(conflict_path.clone()),
                                true,
                                window,
                                cx,
                            );
                        }))
                })
                .child(pill(
                    op_label,
                    theme().danger_bg,
                    theme().danger_border,
                    theme().error,
                )),
        );
    }
    if is_locked {
        let lock_tip = match wt
            .locked
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(reason) => {
                if is_zh() {
                    format!("工作树已锁定：{reason}\n锁定后不可被自动清理或常规移除")
                } else {
                    format!("Worktree locked: {reason}\nProtected from pruning and normal removal")
                }
            }
            None => tr(
                "工作树已锁定：受保护不可被自动清理或常规移除",
                "Worktree locked: protected from pruning and normal removal",
            )
            .to_owned(),
        };
        top_row = top_row.child(
            div()
                .id(("wt-locked-pill", idx))
                .flex_shrink_0()
                .tooltip(tooltip(lock_tip))
                .child(pill(
                    tr("已锁定", "Locked"),
                    theme().remote_bg,
                    theme().remote_border,
                    theme().remote_text,
                )),
        );
    }
    if is_prunable {
        let prune_tip = match wt
            .prunable
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(reason) => {
                if is_zh() {
                    format!("工作树目录已失效：{reason}\n可使用上方「清理」或右键清理移除记录")
                } else {
                    format!(
                        "Stale prunable worktree: {reason}\nUse Prune above or from menu to clean up"
                    )
                }
            }
            None => tr(
                "工作树目录已丢失或失效，可执行清理（Prune）",
                "Missing or stale worktree directory; safe to prune",
            )
            .to_owned(),
        };
        top_row = top_row.child(
            div()
                .id(("wt-prunable-pill", idx))
                .flex_shrink_0()
                .tooltip(tooltip(prune_tip))
                .child(pill(
                    tr("已失效", "Prunable"),
                    theme().danger_bg,
                    theme().danger_border,
                    theme().error,
                )),
        );
    }
    top_row = top_row.child(more_btn);

    let mut bottom_row = div().flex().items_center().gap(px(5.)).min_w_0().child(
        elide(dir_name)
            .flex_1()
            .text_size(rems(0.71))
            .text_color(rgb(theme().subtle)),
    );

    if let Some(changes) = dirty_count {
        let (bg, border, fg, dot) = if changes.has_conflicts {
            (
                theme().danger_bg,
                theme().danger_border,
                theme().error,
                theme().error,
            )
        } else {
            (
                theme().accent_bg,
                theme().accent_border,
                theme().link,
                theme().link,
            )
        };
        let dirty_path = wt.path.clone();
        let count_str = if changes.files > 99 {
            "99+".to_owned()
        } else {
            changes.files.to_string()
        };
        let dirty_tip = if changes.has_conflicts {
            if is_zh() {
                format!(
                    "{} 个本地改动（含未解决冲突）\n点击切入并打开 Commit 解决冲突",
                    changes.files
                )
            } else {
                format!(
                    "{} local change(s) with unresolved conflicts\nClick to switch and resolve in Commit",
                    changes.files
                )
            }
        } else if is_zh() {
            format!(
                "{} 个未提交本地改动\n点击切入并打开 Commit 面板",
                changes.files
            )
        } else {
            format!(
                "{} uncommitted local change(s)\nClick to switch and open Commit",
                changes.files
            )
        };
        bottom_row = bottom_row.child(
            div()
                .id(("wt-dirty-badge", idx))
                .flex_shrink_0()
                .px(px(4.5))
                .py(px(0.5))
                .rounded(px(4.))
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(border))
                .flex()
                .items_center()
                .gap(px(3.))
                .text_size(rems(0.65))
                .line_height(rems(0.88))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(fg))
                .tooltip(tooltip(dirty_tip))
                .hover(|s| s.border_color(rgb(theme().brand)))
                .when(clickable, |badge| {
                    badge.on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.select_linked_worktree(Some(dirty_path.clone()), true, window, cx);
                    }))
                })
                .child(
                    div()
                        .size(px(4.5))
                        .flex_shrink_0()
                        .rounded(px(999.))
                        .bg(rgb(dot)),
                )
                .child(count_str),
        );
    }

    if let Some((ahead, behind)) = ahead_behind {
        if behind > 0 {
            let sync_clickable =
                !wt.is_main && clickable && writable && in_progress.is_none() && !has_conflicts;
            let sync_path = wt.path.clone();
            let behind_tip = if sync_clickable {
                if is_zh() {
                    format!(
                        "落后主工作树（{main_branch}）{behind} 个提交\n并非远程分支差异 · 点击打开同步/拉平窗口"
                    )
                } else {
                    format!(
                        "{behind} commit(s) behind main worktree ({main_branch})\nNot remote tracking divergence · Click to sync"
                    )
                }
            } else if is_zh() {
                format!("落后主工作树（{main_branch}）{behind} 个提交\n并非远程分支差异")
            } else {
                format!(
                    "{behind} commit(s) behind main worktree ({main_branch})\nNot remote tracking divergence"
                )
            };
            bottom_row = bottom_row.child(
                div()
                    .id(("wt-behind-badge", idx))
                    .flex_shrink_0()
                    .px(px(4.5))
                    .py(px(0.5))
                    .rounded(px(4.))
                    .bg(rgb(theme().accent_bg))
                    .border_1()
                    .border_color(rgb(theme().accent_border))
                    .text_size(rems(0.65))
                    .line_height(rems(0.88))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme().link))
                    .tooltip(tooltip(behind_tip))
                    .when(sync_clickable, |badge| {
                        badge
                            .cursor_pointer()
                            .hover(|s| s.border_color(rgb(theme().brand)))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                view.open_sync_worktree_for(sync_path.clone(), window, cx);
                            }))
                    })
                    .child(format!("↓{behind}")),
            );
        }
        if ahead > 0 {
            let ahead_tip = if is_zh() {
                format!("领先主工作树（{main_branch}）{ahead} 个提交\n尚未合并到主工作树")
            } else {
                format!(
                    "{ahead} commit(s) ahead of main worktree ({main_branch})\nNot yet merged into main worktree"
                )
            };
            bottom_row = bottom_row.child(
                div()
                    .id(("wt-ahead-badge", idx))
                    .flex_shrink_0()
                    .px(px(4.5))
                    .py(px(0.5))
                    .rounded(px(4.))
                    .bg(rgb(theme().success_bg))
                    .border_1()
                    .border_color(rgb(theme().success_border))
                    .text_size(rems(0.65))
                    .line_height(rems(0.88))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme().success))
                    .tooltip(tooltip(ahead_tip))
                    .child(format!("↑{ahead}")),
            );
        }
    }

    div()
        .h(px(62.))
        .pb(px(4.))
        .child(card.child(top_row).child(bottom_row))
        .into_any_element()
}

fn short_oid(oid: &str) -> &str {
    oid.get(..8).unwrap_or(oid)
}

fn worktree_display_branch(wt: &LinkedWorktreeInfo) -> String {
    if wt.bare {
        return "bare".to_owned();
    }
    if let Some(branch) = &wt.branch {
        return branch.clone();
    }
    let short = wt
        .head_oid
        .as_deref()
        .map(|o| o.chars().take(8).collect::<String>())
        .unwrap_or_else(|| "HEAD".to_owned());
    if wt.detached {
        format!("detached @ {short}")
    } else {
        short
    }
}

fn sanitize_branch_dir_suffix(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let mapped = match ch {
            '/' | '\\' | ' ' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ if ch.is_control() => '-',
            _ => ch,
        };
        if mapped == '-' {
            if !prev_dash && !out.is_empty() {
                out.push('-');
                prev_dash = true;
            }
        } else {
            out.push(mapped);
            prev_dash = false;
        }
    }
    while out.ends_with('-') || out.ends_with('.') {
        out.pop();
    }
    out
}

fn suggest_worktree_path(owner_root: &Path, branch_or_ref: &str) -> String {
    let suffix = sanitize_branch_dir_suffix(branch_or_ref);
    if suffix.is_empty() {
        return String::new();
    }
    let clean_root = githalo::platform::display_path(owner_root);
    let parent = clean_root.parent().unwrap_or(clean_root.as_ref());
    let repo_name = clean_root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("repo");
    parent
        .join(format!("{repo_name}-{suffix}"))
        .to_string_lossy()
        .into_owned()
}

fn open_in_terminal(dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .args(["-a", "Terminal"])
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                if is_zh() {
                    format!("无法打开终端（{e}）")
                } else {
                    format!("Failed to launch Terminal ({e})")
                }
            })
    }
    #[cfg(target_os = "windows")]
    {
        githalo::platform::open_terminal(dir)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let candidates: [(&str, &[&str]); 5] = [
            ("x-terminal-emulator", &["--working-directory"]),
            ("gnome-terminal", &["--working-directory"]),
            ("konsole", &["--workdir"]),
            ("alacritty", &["--working-directory"]),
            ("kitty", &["--directory"]),
        ];
        for (bin, args) in candidates {
            if Command::new(bin)
                .args(args)
                .arg(dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        Err(if is_zh() {
            "未找到可用的系统终端应用".to_owned()
        } else {
            "No supported terminal emulator found".to_owned()
        })
    }
}
