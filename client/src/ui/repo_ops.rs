use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use githalo::branch_ops::BranchSnapshot;
use githalo::conflict_ops::{ConflictSide, ConflictStrategy};
use githalo::history_ops::{ResetMode, RevertOptions, RevertStatus};
use githalo::i18n::{is_zh, tr};
use githalo::merge_ops::{MergeMode, MergeRelation, MergeStatus};
use githalo::staging::{
    ChangeKind, ChangesHead, ChangesSnapshot, CommitOptions, CommitScope, DiffSide, FileChange,
};
use githalo::workspace::{Action, Panel, RepoOpAction, RepoOpPreview};
use githalo::worktree::WorktreeTarget;
use gpui::{
    AnyElement, Context, Div, Entity, Focusable, FontWeight, Pixels, Role, SharedString, Stateful,
    Toggled, Window, div, prelude::*, px, rgb,
};

use super::components::*;
use super::daily::check_indicator;
use super::operations::{branch_label, review_detail};
use super::overlay::{Dialog, Overlay, dialog_heading};
use super::{Confirm, DesktopView, TextField};

pub(super) struct UndoCommitDialog {
    pub(super) target: WorktreeTarget,
    pub(super) oid: String,
    pub(super) subject: String,
}

pub(super) struct ResetDialog {
    pub(super) target: WorktreeTarget,
    pub(super) oid: String,
    pub(super) mode: ResetMode,
}

pub(super) struct RevertDialog {
    pub(super) target: WorktreeTarget,
    pub(super) oid: String,
    pub(super) mainline: usize,
}

pub(super) struct MergeDialog {
    pub(super) target: WorktreeTarget,
    pub(super) source_ref: OsString,
    pub(super) mode: MergeMode,
}

pub(super) struct TagForm {
    pub(super) target: WorktreeTarget,
    pub(super) oid: String,
    pub(super) name_input: Entity<TextField>,
    pub(super) message_input: Entity<TextField>,
    pub(super) error: Option<SharedString>,
}

pub(super) struct DeleteTagDialog {
    pub(super) target: WorktreeTarget,
    pub(super) name: String,
}

pub(super) struct BranchAtForm {
    pub(super) target: WorktreeTarget,
    pub(super) start_oid: String,
    pub(super) start_subject: String,
    pub(super) input: Entity<TextField>,
    pub(super) checkout: bool,
    pub(super) error: Option<SharedString>,
}

pub(super) struct RenameBranchForm {
    pub(super) snapshot: Arc<BranchSnapshot>,
    pub(super) reference: OsString,
    pub(super) current_name: String,
    pub(super) input: Entity<TextField>,
    pub(super) error: Option<SharedString>,
}

pub(super) struct DeleteBranchForm {
    pub(super) snapshot: Arc<BranchSnapshot>,
    pub(super) reference: OsString,
    pub(super) name: String,
    pub(super) force: bool,
}

pub(super) struct ResolveConflictDialog {
    pub(super) target: WorktreeTarget,
    pub(super) path: PathBuf,
    pub(super) custom_mode: bool,
    custom_seeded: bool,
    show_base: bool,
    pub(super) custom_input: Entity<TextField>,
}

pub(super) struct RollbackDialog {
    pub(super) target: WorktreeTarget,
    pub(super) head: ChangesHead,
    pub(super) files: Vec<(DiffSide, FileChange)>,
}

pub(super) struct AmendDialog {
    pub(super) target: WorktreeTarget,
    pub(super) snapshot: Arc<ChangesSnapshot>,
    pub(super) head: ChangesHead,
    pub(super) head_oid: String,
    pub(super) scope: CommitScope,
    pub(super) scope_summary: String,
    pub(super) message: String,
    pub(super) options: CommitOptions,
}

impl DesktopView {
    pub(super) fn dispatch_repo_op(&mut self, action: RepoOpAction, cx: &mut Context<Self>) {
        self.dispatch(Action::RepoOp(Box::new(action)), cx);
    }

    pub(super) fn active_merge(&self) -> Option<&Arc<MergeStatus>> {
        self.workspace
            .repo_ops
            .merge_status
            .as_ref()
            .filter(|status| Some(status.worktree()) == self.active_worktree())
    }

    pub(super) fn active_revert(&self) -> Option<&Arc<RevertStatus>> {
        self.workspace
            .repo_ops
            .revert_status
            .as_ref()
            .filter(|status| Some(status.worktree()) == self.active_worktree())
    }

    pub(super) fn has_ongoing_operation(&self) -> bool {
        self.active_cherry_pick().is_some()
            || self.active_merge().is_some()
            || self.active_revert().is_some()
            || self.active_rebase().is_some()
    }

    pub(super) fn can_start_repo_op(&self) -> bool {
        self.daily_can_write()
            && !self.workspace.cherry_pick.loading
            && !self.workspace.cherry_pick.preparing
            && !self.workspace.repo_ops.loading
            && !self.workspace.repo_ops.preparing
            && !self.has_ongoing_operation()
    }

    pub(super) fn open_undo_commit_dialog(
        &mut self,
        oid: String,
        subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_repo_op() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::UndoCommit(UndoCommitDialog {
                target,
                oid,
                subject,
            }),
            window,
            cx,
        );
    }

    pub(super) fn open_reset_dialog(
        &mut self,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_repo_op() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::Reset(ResetDialog {
                target: target.clone(),
                oid: oid.clone(),
                mode: ResetMode::Mixed,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::PrepareReset { target, oid }, cx);
    }

    pub(super) fn open_revert_dialog(
        &mut self,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_repo_op() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::Revert(RevertDialog {
                target: target.clone(),
                oid: oid.clone(),
                mainline: 1,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::PrepareRevert { target, oid }, cx);
    }

    pub(super) fn open_merge_dialog(
        &mut self,
        source_ref: OsString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_repo_op() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::Merge(MergeDialog {
                target: target.clone(),
                source_ref: source_ref.clone(),
                mode: MergeMode::Default,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::PrepareMerge { target, source_ref }, cx);
    }

    pub(super) fn open_create_tag_dialog(
        &mut self,
        oid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        let name_input = cx.new(|cx| {
            TextField::new(
                tr("标签名（如 v1.0.0）", "Tag name (e.g. v1.0.0)"),
                String::new(),
                false,
                cx,
            )
        });
        let message_input = cx.new(|cx| {
            TextField::new(
                tr(
                    "可选：附注标签说明（留空则创建轻量标签）",
                    "Optional: tag message (leave empty for a lightweight tag)",
                ),
                String::new(),
                false,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::CreateTag(TagForm {
                target,
                oid,
                name_input: name_input.clone(),
                message_input,
                error: None,
            }),
            window,
            cx,
        );
        name_input.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn open_create_branch_at_dialog(
        &mut self,
        start_oid: String,
        start_subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        let input = cx.new(|cx| {
            TextField::new(
                tr("新分支名称", "New branch name"),
                String::new(),
                false,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::CreateBranchAt(BranchAtForm {
                target,
                start_oid,
                start_subject,
                input: input.clone(),
                checkout: true,
                error: None,
            }),
            window,
            cx,
        );
        input.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn open_rename_branch_dialog(
        &mut self,
        snapshot: Arc<BranchSnapshot>,
        reference: OsString,
        current_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() || self.active_worktree() != Some(snapshot.worktree()) {
            return;
        }
        let input = cx.new(|cx| {
            TextField::new(
                tr("新分支名称", "New branch name"),
                current_name.clone(),
                true,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::RenameBranch(RenameBranchForm {
                snapshot,
                reference,
                current_name,
                input: input.clone(),
                error: None,
            }),
            window,
            cx,
        );
        input.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn open_delete_branch_dialog(
        &mut self,
        snapshot: Arc<BranchSnapshot>,
        reference: OsString,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() || self.active_worktree() != Some(snapshot.worktree()) {
            return;
        }
        self.open_confirmation(
            Dialog::DeleteBranch(DeleteBranchForm {
                snapshot,
                reference,
                name,
                force: false,
            }),
            window,
            cx,
        );
    }

    pub(super) fn ongoing_operation_banner(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        self.cherry_pick_banner(cx)
            .or_else(|| self.merge_banner(cx))
            .or_else(|| self.revert_banner(cx))
            .or_else(|| self.rebase_banner(cx))
    }

    pub(super) fn commit_panel_ongoing_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        self.commit_panel_cherry_pick_banner(cx)
            .or_else(|| self.commit_panel_merge_banner(cx))
            .or_else(|| self.commit_panel_revert_banner(cx))
            .or_else(|| self.commit_panel_rebase_banner(cx))
    }

    fn merge_banner(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let status = self.active_merge()?.clone();
        let conflicts = status.conflicts();
        let has_conflicts = !conflicts.is_empty();
        let writable = self.daily_can_write() && !self.workspace.repo_ops.loading;
        let can_commit = writable && !has_conflicts;

        let (accent, badge_bg, badge_border, badge_fg, badge_label, subtitle) = if has_conflicts {
            (
                theme().error,
                theme().danger_bg,
                theme().danger_border,
                theme().error,
                if is_zh() {
                    format!("合并冲突 · {} 个文件", conflicts.len())
                } else {
                    format!("Merge Conflicts · {}", conflicts.len())
                },
                tr(
                    "解决磁盘冲突后点击「标记已解决」或在终端 git add，再完成合并提交",
                    "Resolve conflicts then click Mark Resolved or git add before completing the merge commit",
                ),
            )
        } else {
            (
                theme().success,
                theme().success_bg,
                theme().success_border,
                theme().success,
                tr("合并就绪", "Merge Ready").to_owned(),
                tr(
                    "所有冲突已解决并暂存，可以完成合并提交",
                    "All conflicts are resolved and staged; ready to complete the merge commit",
                ),
            )
        };
        let target_branch = short_branch_label(status.branch_ref(), status.head_oid());
        let commit_status = status.clone();
        let abort_status = status.clone();
        let resolve_status = status.clone();

        Some(
            div()
                .id("merge-banner")
                .flex_shrink_0()
                .mx(px(8.))
                .mt(px(8.))
                .mb(px(4.))
                .rounded(px(7.))
                .border_1()
                .border_color(rgb(badge_border))
                .bg(rgb(theme().card))
                .overflow_hidden()
                .shadow_sm()
                .flex()
                .child(div().w(px(3.)).flex_shrink_0().bg(rgb(accent)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .min_w_0()
                                .child(pill(badge_label, badge_bg, badge_border, badge_fg))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .child(
                                            elide(status.merge_message().to_owned())
                                                .font_weight(FontWeight::MEDIUM),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(rgb(theme().subtle))
                                                .child("→"),
                                        )
                                        .child(pill(
                                            target_branch,
                                            theme().accent_bg,
                                            theme().accent_border,
                                            theme().link,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .flex_shrink_0()
                                        .when(has_conflicts, |row| {
                                            row.child(
                                                command_button(
                                                    "open-merge-conflicts",
                                                    tr("查看冲突", "View Conflicts"),
                                                    false,
                                                    true,
                                                )
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.sidebar_visible = true;
                                                    view.dispatch(
                                                        Action::ShowPanel(Panel::Commit),
                                                        cx,
                                                    );
                                                    view.refresh_app_menus(cx);
                                                })),
                                            )
                                        })
                                        .child(
                                            icon_button(
                                                "reload-merge-state",
                                                Icon::Reload,
                                                tr("刷新合并状态", "Refresh Merge State"),
                                            )
                                            .on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.dispatch_repo_op(
                                                        RepoOpAction::ReloadStates,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                        .child(
                                            command_button(
                                                "commit-merge",
                                                tr("完成合并提交", "Complete Merge"),
                                                !has_conflicts,
                                                can_commit,
                                            )
                                            .when(
                                                can_commit,
                                                |btn| {
                                                    btn.on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            view.dispatch_repo_op(
                                                                RepoOpAction::CommitMerge {
                                                                    status: commit_status.clone(),
                                                                    message: None,
                                                                },
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                },
                                            ),
                                        )
                                        .child(
                                            danger_button(
                                                "abort-merge",
                                                tr("中止…", "Abort…"),
                                                writable,
                                            )
                                            .when(
                                                writable,
                                                |btn| {
                                                    btn.on_click(cx.listener(
                                                        move |view, _, window, cx| {
                                                            view.open_confirmation(
                                                                Dialog::AbortMerge(
                                                                    abort_status.clone(),
                                                                ),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(theme().muted))
                                .child(subtitle),
                        )
                        .when(has_conflicts, |body| {
                            body.child(self.conflict_file_rows(
                                "merge-conflict",
                                conflicts,
                                writable,
                                move |view, path, cx| {
                                    view.dispatch_repo_op(
                                        RepoOpAction::MarkMergeResolved {
                                            status: resolve_status.clone(),
                                            path,
                                        },
                                        cx,
                                    );
                                },
                                cx,
                            ))
                        }),
                ),
        )
    }

    fn revert_banner(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let status = self.active_revert()?.clone();
        let conflicts = status.conflicts();
        let has_conflicts = !conflicts.is_empty();
        let empty_commit = status.is_empty_commit();
        let writable = self.daily_can_write() && !self.workspace.repo_ops.loading;
        let can_continue = writable && !has_conflicts && !empty_commit;

        let (accent, badge_bg, badge_border, badge_fg, badge_label, subtitle) = if has_conflicts {
            (
                theme().error,
                theme().danger_bg,
                theme().danger_border,
                theme().error,
                if is_zh() {
                    format!("Revert 冲突 · {} 个文件", conflicts.len())
                } else {
                    format!("Revert Conflicts · {}", conflicts.len())
                },
                tr(
                    "解决磁盘冲突后点击「标记已解决」或在终端 git add，再继续 Revert",
                    "Resolve conflicts then click Mark Resolved or git add before continuing Revert",
                ),
            )
        } else if empty_commit {
            (
                theme().warning,
                theme().warn_bg,
                theme().warn_border,
                theme().warning,
                tr("Revert 空提交", "Empty Revert").to_owned(),
                tr(
                    "当前暂存区相对 HEAD 没有剩余变更，可直接中止",
                    "No remaining changes relative to HEAD; abort to clean up",
                ),
            )
        } else {
            (
                theme().success,
                theme().success_bg,
                theme().success_border,
                theme().success,
                tr("Revert 就绪", "Revert Ready").to_owned(),
                tr(
                    "冲突已解决并暂存，可以继续完成反向提交",
                    "All conflicts are resolved and staged; ready to complete the revert commit",
                ),
            )
        };
        let target_branch = short_branch_label(status.branch_ref(), status.head_oid());
        let short_rev = short_oid(status.revert_head()).to_owned();
        let continue_status = status.clone();
        let abort_status = status.clone();
        let resolve_status = status.clone();

        Some(
            div()
                .id("revert-banner")
                .flex_shrink_0()
                .mx(px(8.))
                .mt(px(8.))
                .mb(px(4.))
                .rounded(px(7.))
                .border_1()
                .border_color(rgb(badge_border))
                .bg(rgb(theme().card))
                .overflow_hidden()
                .shadow_sm()
                .flex()
                .child(div().w(px(3.)).flex_shrink_0().bg(rgb(accent)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .min_w_0()
                                .child(pill(badge_label, badge_bg, badge_border, badge_fg))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(rgb(theme().link))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(short_rev),
                                        )
                                        .child(
                                            elide(status.commit_subject().to_owned())
                                                .font_weight(FontWeight::MEDIUM),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(rgb(theme().subtle))
                                                .child("→"),
                                        )
                                        .child(pill(
                                            target_branch,
                                            theme().accent_bg,
                                            theme().accent_border,
                                            theme().link,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .flex_shrink_0()
                                        .when(has_conflicts, |row| {
                                            row.child(
                                                command_button(
                                                    "open-revert-conflicts",
                                                    tr("查看冲突", "View Conflicts"),
                                                    false,
                                                    true,
                                                )
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.sidebar_visible = true;
                                                    view.dispatch(
                                                        Action::ShowPanel(Panel::Commit),
                                                        cx,
                                                    );
                                                    view.refresh_app_menus(cx);
                                                })),
                                            )
                                        })
                                        .child(
                                            icon_button(
                                                "reload-revert-state",
                                                Icon::Reload,
                                                tr("刷新 Revert 状态", "Refresh Revert State"),
                                            )
                                            .on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.dispatch_repo_op(
                                                        RepoOpAction::ReloadStates,
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                        .when(!empty_commit, |row| {
                                            row.child(
                                                command_button(
                                                    "continue-revert",
                                                    tr("继续 Revert", "Continue Revert"),
                                                    !has_conflicts,
                                                    can_continue,
                                                )
                                                .when(can_continue, |btn| {
                                                    btn.on_click(cx.listener(
                                                        move |view, _, _, cx| {
                                                            view.dispatch_repo_op(
                                                                RepoOpAction::ContinueRevert {
                                                                    status: continue_status.clone(),
                                                                },
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                }),
                                            )
                                        })
                                        .child(
                                            danger_button(
                                                "abort-revert",
                                                tr("中止…", "Abort…"),
                                                writable,
                                            )
                                            .when(
                                                writable,
                                                |btn| {
                                                    btn.on_click(cx.listener(
                                                        move |view, _, window, cx| {
                                                            view.open_confirmation(
                                                                Dialog::AbortRevert(
                                                                    abort_status.clone(),
                                                                ),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                },
                                            ),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(theme().muted))
                                .child(subtitle),
                        )
                        .when(has_conflicts, |body| {
                            body.child(self.conflict_file_rows(
                                "revert-conflict",
                                conflicts,
                                writable,
                                move |view, path, cx| {
                                    view.dispatch_repo_op(
                                        RepoOpAction::MarkRevertResolved {
                                            status: resolve_status.clone(),
                                            path,
                                        },
                                        cx,
                                    );
                                },
                                cx,
                            ))
                        }),
                ),
        )
    }

    pub(super) fn conflict_file_rows(
        &self,
        prefix: &'static str,
        conflicts: &[std::path::PathBuf],
        writable: bool,
        on_resolve: impl Fn(&mut Self, std::path::PathBuf, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let shown = conflicts.iter().take(6);
        let extra = conflicts.len().saturating_sub(6);
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .pt(px(2.))
            .children(shown.enumerate().map(|(index, path)| {
                let display = path.display().to_string();
                let resolve_path = path.clone();
                let handler = on_resolve.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .bg(rgb(theme().panel))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .child(icon(Icon::File, theme().error))
                    .child(
                        elide(display)
                            .id((prefix, index))
                            .flex_1()
                            .text_color(rgb(theme().text)),
                    )
                    .child(
                        command_button(
                            (prefix, 2000 + index),
                            tr("三方解冲突…", "Resolve 3-way…"),
                            true,
                            writable,
                        )
                        .h(px(23.))
                        .text_size(px(11.5))
                        .when(writable, |btn| {
                            let open_path = path.clone();
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.open_resolve_conflict_dialog(open_path.clone(), window, cx);
                            }))
                        }),
                    )
                    .child(
                        command_button(
                            (prefix, 1000 + index),
                            tr("标记已解决", "Mark resolved"),
                            false,
                            writable,
                        )
                        .h(px(23.))
                        .text_size(px(11.5))
                        .when(writable, |btn| {
                            btn.on_click(cx.listener(move |view, _, _, cx| {
                                handler(view, resolve_path.clone(), cx);
                            }))
                        }),
                    )
            }))
            .when(extra > 0, |list| {
                list.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme().subtle))
                        .child(if is_zh() {
                            format!("另有 {extra} 个冲突文件，可在 Commit 页查看")
                        } else {
                            format!("{extra} more conflicted files, see the Commit page")
                        }),
                )
            })
    }

    fn commit_panel_merge_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let status = self.active_merge()?.clone();
        let conflicts = status.conflicts().len();
        let writable = self.daily_can_write() && !self.workspace.repo_ops.loading;
        let can_commit = writable && conflicts == 0;
        let commit_status = status.clone();
        let abort_status = status.clone();
        let (border, fg, summary) = if conflicts > 0 {
            (
                theme().danger_border,
                theme().error,
                if is_zh() {
                    format!("合并冲突 · 剩 {conflicts} 个文件")
                } else {
                    format!("Merge conflicts · {conflicts} files left")
                },
            )
        } else {
            (
                theme().success_border,
                theme().success,
                tr("合并就绪 · 可完成提交", "Merge ready · you can commit").to_owned(),
            )
        };
        Some(
            div()
                .mx(px(7.))
                .mt(px(6.))
                .p(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(theme().card))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(fg))
                        .child(summary),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme().muted))
                        .child(status.merge_message().to_owned()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            command_button(
                                "sidebar-commit-merge",
                                tr("完成合并", "Complete merge"),
                                conflicts == 0,
                                can_commit,
                            )
                            .h(px(24.))
                            .text_size(px(11.5))
                            .when(can_commit, |btn| {
                                btn.on_click(cx.listener(move |view, _, _, cx| {
                                    view.dispatch_repo_op(
                                        RepoOpAction::CommitMerge {
                                            status: commit_status.clone(),
                                            message: None,
                                        },
                                        cx,
                                    );
                                }))
                            }),
                        )
                        .child(
                            danger_button("sidebar-abort-merge", tr("中止…", "Abort…"), writable)
                                .h(px(24.))
                                .text_size(px(11.5))
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(move |view, _, window, cx| {
                                        view.open_confirmation(
                                            Dialog::AbortMerge(abort_status.clone()),
                                            window,
                                            cx,
                                        );
                                    }))
                                }),
                        ),
                ),
        )
    }

    fn commit_panel_revert_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let status = self.active_revert()?.clone();
        let conflicts = status.conflicts().len();
        let writable = self.daily_can_write() && !self.workspace.repo_ops.loading;
        let can_continue = writable && conflicts == 0 && !status.is_empty_commit();
        let continue_status = status.clone();
        let abort_status = status.clone();
        let (border, fg, summary) = if conflicts > 0 {
            (
                theme().danger_border,
                theme().error,
                if is_zh() {
                    format!("Revert 冲突 · 剩 {conflicts} 个文件")
                } else {
                    format!("Revert conflicts · {conflicts} files left")
                },
            )
        } else if status.is_empty_commit() {
            (
                theme().warn_border,
                theme().warning,
                tr("Revert 空提交 · 可中止", "Empty revert · you can abort").to_owned(),
            )
        } else {
            (
                theme().success_border,
                theme().success,
                tr(
                    "Revert 就绪 · 可继续提交",
                    "Revert ready · you can continue",
                )
                .to_owned(),
            )
        };
        Some(
            div()
                .mx(px(7.))
                .mt(px(6.))
                .p(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(theme().card))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(fg))
                        .child(summary),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme().muted))
                        .child(format!(
                            "{}  {}",
                            short_oid(status.revert_head()),
                            status.commit_subject()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when(!status.is_empty_commit(), |row| {
                            row.child(
                                command_button(
                                    "sidebar-continue-revert",
                                    tr("继续", "Continue"),
                                    conflicts == 0,
                                    can_continue,
                                )
                                .h(px(24.))
                                .text_size(px(11.5))
                                .when(can_continue, |btn| {
                                    btn.on_click(cx.listener(move |view, _, _, cx| {
                                        view.dispatch_repo_op(
                                            RepoOpAction::ContinueRevert {
                                                status: continue_status.clone(),
                                            },
                                            cx,
                                        );
                                    }))
                                }),
                            )
                        })
                        .child(
                            danger_button("sidebar-abort-revert", tr("中止…", "Abort…"), writable)
                                .h(px(24.))
                                .text_size(px(11.5))
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(move |view, _, window, cx| {
                                        view.open_confirmation(
                                            Dialog::AbortRevert(abort_status.clone()),
                                            window,
                                            cx,
                                        );
                                    }))
                                }),
                        ),
                ),
        )
    }

    pub(super) fn undo_commit_dialog(
        &self,
        dialog: &UndoCommitDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.can_start_repo_op() && self.active_worktree() == Some(&dialog.target);
        let target = dialog.target.clone();
        let oid = dialog.oid.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr("撤销最近提交（Undo Commit）", "Undo last commit")))
            .child(review_detail(tr("仓库", "Repository"), githalo::platform::display_path(&dialog.target.root).display().to_string()))
            .child(review_detail(
                tr("撤销提交", "Undo commit"),
                format!("{}  {}", short_oid(&dialog.oid), dialog.subject),
            ))
            .child(
                div()
                    .text_color(rgb(theme().muted))
                    .child(tr("将执行 Soft Reset 回到父提交，原提交的全部改动会保留在暂存区中，便于重新编辑后提交。", "This does a soft reset to the parent commit. All changes from the commit stay staged so you can edit and commit again.")),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-undo-commit", tr("取消", "Cancel"), false)
                            .on_click(cx.listener(|view, _, window, cx| view.close_overlay(window, cx))),
                    )
                    .child(
                        command_button("confirm-undo-commit", tr("撤销提交", "Undo commit"), true, enabled)
                            .when(enabled, |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    view.dispatch_repo_op(
                                        RepoOpAction::UndoLastCommit {
                                            target: target.clone(),
                                            head_oid: oid.clone(),
                                        },
                                        cx,
                                    );
                                }))
                            }),
                    ),
            )
    }

    pub(super) fn reset_dialog(
        &self,
        form: &ResetDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let current = self.active_worktree() == Some(&form.target);
        let preview = match &state.preview {
            Some(RepoOpPreview::Reset(p))
                if current && p.worktree() == &form.target && p.target().oid == form.oid =>
            {
                Some(p)
            }
            _ => None,
        };
        let ready = preview.is_some() && self.daily_can_write();
        let mode = form.mode;
        let preview_id = state.preview_id;

        let body = match preview {
            Some(preview) => {
                let target_branch = branch_label(preview.branch_ref(), preview.head_oid());
                let commit = preview.target();
                let modes = [
                    ResetMode::Soft,
                    ResetMode::Mixed,
                    ResetMode::Hard,
                    ResetMode::Keep,
                ];
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w(super::operations::detail_label_width())
                                    .flex_shrink_0()
                                    .text_color(rgb(theme().muted))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr("当前分支", "Current branch")),
                            )
                            .child(pill(target_branch, theme().accent_bg, theme().accent_border, theme().link)),
                    )
                    .child(
                        div()
                            .p(px(10.))
                            .rounded(px(6.))
                            .bg(rgb(theme().panel))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_color(rgb(theme().link))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(short_oid(&commit.oid).to_owned()),
                                    )
                                    .child(
                                        elide(commit.subject.clone())
                                            .flex_1()
                                            .font_weight(FontWeight::SEMIBOLD),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().subtle))
                                    .child(format!(
                                        "{}  ·  {}",
                                        commit.author,
                                        githalo::history::format_commit_short_datetime(commit)
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().muted))
                                    .child(tr("选择 Reset 模式：", "Choose a reset mode:")),
                            )
                            .children(modes.into_iter().enumerate().map(|(i, item)| {
                                let selected = mode == item;
                                let is_hard = item == ResetMode::Hard;
                                div()
                                    .id(("reset-mode", i))
                                    .role(Role::Button)
                                    .aria_selected(selected)
                                    .tab_index(0)
                                    .px(px(9.))
                                    .py(px(6.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(rgb(if selected {
                                        if is_hard { theme().danger_border } else { theme().active_border }
                                    } else {
                                        theme().border
                                    }))
                                    .bg(rgb(if selected {
                                        if is_hard { theme().danger_bg } else { theme().accent_bg }
                                    } else {
                                        theme().panel
                                    }))
                                    .hover(|s| s.bg(rgb(theme().hover)))
                                    .text_color(rgb(if is_hard && selected { theme().error } else { theme().text }))
                                    .child(item.label())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(Overlay::Dialog(Dialog::Reset(form))) =
                                            &mut view.overlay
                                        {
                                            form.mode = item;
                                            cx.notify();
                                        }
                                    }))
                            })),
                    )
                    .when(mode == ResetMode::Hard, |box_div| {
                        let dirty = preview.dirty_files();
                        let warning = if dirty > 0 {
                            if is_zh() { format!(
                                "高风险操作：Hard Reset 将永久丢弃当前工作区和暂存区中 {dirty} 个已跟踪文件的未提交修改！"
                            ) } else { format!(
                                "High risk: a hard reset will permanently discard uncommitted changes in {dirty} tracked files in the working tree and index."
                            ) }
                        } else {
                            tr("高风险操作：Hard Reset 将强制覆盖暂存区与工作区为目标提交状态，不可撤销。", "High risk: a hard reset overwrites the index and working tree with the target commit. This cannot be undone.").into()
                        };
                        box_div.child(
                            div()
                                .px(px(10.))
                                .py(px(7.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme().danger_border))
                                .bg(rgb(theme().danger_bg))
                                .text_size(px(11.5))
                                .text_color(rgb(theme().error))
                                .child(warning),
                        )
                    })
            }
            None => div().text_color(rgb(theme().subtle)).child(
                if state.preparing {
                    tr("正在读取 Reset 预览…", "Loading reset preview…")
                } else {
                    state.error.as_deref().unwrap_or(tr(
                        "预览已更新，请重新选择",
                        "Preview updated, please choose again",
                    ))
                }
                .to_owned(),
            ),
        };

        let confirm_btn = if mode == ResetMode::Hard {
            danger_button(
                "confirm-reset",
                tr("确认 Hard Reset", "Confirm hard reset"),
                ready,
            )
        } else {
            command_button(
                "confirm-reset",
                tr("确认 Reset", "Confirm reset"),
                true,
                ready,
            )
        }
        .when(ready, |btn| {
            btn.on_click(cx.listener(move |view, _, window, cx| {
                view.dispatch_repo_op(RepoOpAction::ExecuteReset { preview_id, mode }, cx);
                view.dismiss_overlay_after_submit(window, cx);
            }))
        });

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h_0()
            .child(dialog_heading(tr(
                "重置当前分支（Reset）",
                "Reset current branch",
            )))
            .child(
                div()
                    .id("reset-review-body")
                    .min_h_0()
                    .max_h(viewport_height - px(146.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(review_detail(
                        tr("仓库", "Repository"),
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
                        text_button("cancel-reset", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(confirm_btn),
            )
    }

    pub(super) fn revert_dialog(
        &self,
        form: &RevertDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let current = self.active_worktree() == Some(&form.target);
        let preview = match &state.preview {
            Some(RepoOpPreview::Revert(p))
                if current && p.worktree() == &form.target && p.commit().oid == form.oid =>
            {
                Some(p)
            }
            _ => None,
        };
        let ready = preview.is_some() && self.daily_can_write();
        let preview_id = state.preview_id;
        let mainline = form.mainline;
        let is_merge = preview.is_some_and(|p| p.is_merge_commit());

        let body = match preview {
            Some(preview) => {
                let target_branch = branch_label(preview.branch_ref(), preview.head_oid());
                let commit = preview.commit();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .w(super::operations::detail_label_width())
                                    .flex_shrink_0()
                                    .text_color(rgb(theme().muted))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tr("写入分支", "Write to branch")),
                            )
                            .child(pill(
                                target_branch,
                                theme().accent_bg,
                                theme().accent_border,
                                theme().link,
                            )),
                    )
                    .child(
                        div()
                            .p(px(10.))
                            .rounded(px(6.))
                            .bg(rgb(theme().panel))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_color(rgb(theme().link))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(short_oid(&commit.oid).to_owned()),
                                    )
                                    .child(
                                        elide(commit.subject.clone())
                                            .flex_1()
                                            .font_weight(FontWeight::SEMIBOLD),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().subtle))
                                    .child(format!(
                                        "{}  ·  {}",
                                        commit.author,
                                        githalo::history::format_commit_short_datetime(commit)
                                    )),
                            ),
                    )
                    .when(preview.is_merge_commit(), |box_div| {
                        let parents = commit.parents.clone();
                        box_div.child(
                            div()
                                .p(px(9.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme().border))
                                .bg(rgb(theme().card))
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(rgb(theme().muted))
                                        .child(tr("合并提交 · 选择主线父提交（-m）：", "Merge commit · choose the mainline parent (-m):")),
                                )
                                .child(div().flex().flex_wrap().gap(px(6.)).children(
                                    parents.into_iter().enumerate().map(|(i, p_oid)| {
                                        let num = i + 1;
                                        command_button(
                                            ("revert-mainline", num),
                                            if is_zh() { format!("父提交 {num}（{}）", short_oid(&p_oid)) } else { format!("Parent {num} ({})", short_oid(&p_oid)) },
                                            form.mainline == num,
                                            true,
                                        )
                                        .h(px(24.))
                                        .text_size(px(11.5))
                                        .on_click(
                                            cx.listener(move |view, _, _, cx| {
                                                if let Some(Overlay::Dialog(Dialog::Revert(form))) =
                                                    &mut view.overlay
                                                {
                                                    form.mainline = num;
                                                    cx.notify();
                                                }
                                            }),
                                        )
                                    }),
                                )),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(theme().muted))
                            .child(if is_zh() { format!(
                                "将创建一条新的反向提交，抵消此提交中 {} 个文件的变更。",
                                preview.files().len()
                            ) } else { format!(
                                "This creates a new commit that undoes the changes to {} files in this commit.",
                                preview.files().len()
                            ) }),
                    )
            }
            None => div().text_color(rgb(theme().subtle)).child(
                if state.preparing {
                    tr("正在读取 Revert 预览…", "Loading revert preview…")
                } else {
                    state.error.as_deref().unwrap_or(tr(
                        "预览已更新，请重新选择",
                        "Preview updated, please choose again",
                    ))
                }
                .to_owned(),
            ),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h_0()
            .child(dialog_heading(tr(
                "确认 Revert（反向提交）",
                "Confirm revert",
            )))
            .child(
                div()
                    .id("revert-review-body")
                    .min_h_0()
                    .max_h(viewport_height - px(146.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(review_detail(
                        tr("仓库", "Repository"),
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
                        text_button("cancel-revert", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        command_button(
                            "confirm-revert",
                            tr("确认 Revert", "Confirm revert"),
                            true,
                            ready,
                        )
                        .when(ready, |btn| {
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.dispatch_repo_op(
                                    RepoOpAction::ExecuteRevert {
                                        preview_id,
                                        options: RevertOptions {
                                            mainline: is_merge.then_some(mainline),
                                        },
                                    },
                                    cx,
                                );
                                view.dismiss_overlay_after_submit(window, cx);
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn merge_dialog(
        &self,
        form: &MergeDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let current = self.active_worktree() == Some(&form.target);
        let preview = match &state.preview {
            Some(RepoOpPreview::Merge(p))
                if current
                    && p.worktree() == &form.target
                    && p.source_ref() == form.source_ref.as_os_str() =>
            {
                Some(p)
            }
            _ => None,
        };
        let ready = preview.is_some() && self.daily_can_write();
        let preview_id = state.preview_id;
        let mode = form.mode;

        let body = match preview {
            Some(preview) => {
                let target_branch = branch_label(preview.branch_ref(), preview.head_oid());
                let (rel_bg, rel_border, rel_fg) = match preview.relation() {
                    MergeRelation::AlreadyUpToDate => {
                        (theme().chrome, theme().border, theme().subtle)
                    }
                    MergeRelation::FastForward => {
                        (theme().success_bg, theme().success_border, theme().success)
                    }
                    MergeRelation::ThreeWay => {
                        (theme().accent_bg, theme().accent_border, theme().link)
                    }
                };
                let modes = [
                    MergeMode::Default,
                    MergeMode::NoFastForward,
                    MergeMode::FastForwardOnly,
                    MergeMode::Squash,
                ];
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(pill(
                                preview.source_display().to_owned(),
                                theme().success_bg,
                                theme().success_border,
                                theme().success,
                            ))
                            .child(
                                div()
                                    .text_color(rgb(theme().subtle))
                                    .child(tr("合并到 →", "Merge into →")),
                            )
                            .child(pill(
                                target_branch,
                                theme().accent_bg,
                                theme().accent_border,
                                theme().link,
                            )),
                    )
                    .child(div().flex().items_center().gap(px(8.)).child(pill(
                        preview.relation().label(),
                        rel_bg,
                        rel_border,
                        rel_fg,
                    )))
                    .child(review_detail(
                        tr("来源提交", "Source commit"),
                        format!(
                            "{}  {}",
                            short_oid(preview.source_oid()),
                            preview.source_subject()
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().muted))
                                    .child(tr("合并策略：", "Merge strategy:")),
                            )
                            .children(modes.into_iter().enumerate().map(|(i, item)| {
                                let selected = mode == item;
                                div()
                                    .id(("merge-mode", i))
                                    .role(Role::Button)
                                    .aria_selected(selected)
                                    .tab_index(0)
                                    .px(px(9.))
                                    .py(px(6.))
                                    .rounded(px(5.))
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
                                    .child(item.label())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(Overlay::Dialog(Dialog::Merge(form))) =
                                            &mut view.overlay
                                        {
                                            form.mode = item;
                                            cx.notify();
                                        }
                                    }))
                            })),
                    )
            }
            None => div().text_color(rgb(theme().subtle)).child(
                if state.preparing {
                    tr("正在读取合并预览…", "Loading merge preview…")
                } else {
                    state.error.as_deref().unwrap_or(tr(
                        "预览已更新，请重新选择分支",
                        "Preview updated, please choose the branch again",
                    ))
                }
                .to_owned(),
            ),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h_0()
            .child(dialog_heading(tr("确认合并分支（Merge）", "Confirm merge")))
            .child(
                div()
                    .id("merge-review-body")
                    .min_h_0()
                    .max_h(viewport_height - px(146.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(review_detail(
                        tr("仓库", "Repository"),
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
                        text_button("cancel-merge", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        command_button(
                            "confirm-merge",
                            tr("确认合并", "Confirm merge"),
                            true,
                            ready,
                        )
                        .when(ready, |btn| {
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.dispatch_repo_op(
                                    RepoOpAction::ExecuteMerge { preview_id, mode },
                                    cx,
                                );
                                view.dismiss_overlay_after_submit(window, cx);
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn abort_merge_dialog(
        &self,
        status: &Arc<MergeStatus>,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.daily_can_write() && self.active_worktree() == Some(status.worktree());
        let status = status.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr("中止合并", "Abort merge")))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&status.worktree().root)
                    .display()
                    .to_string(),
            ))
            .child(review_detail(
                tr("进行中合并", "Merge in progress"),
                status.merge_message().to_owned(),
            ))
            .child(
                div()
                    .text_color(rgb(theme().muted))
                    .child(tr("中止将清除 MERGE_HEAD，并恢复合并开始前的索引和工作区状态。", "Aborting removes MERGE_HEAD and restores the index and working tree to how they were before the merge.")),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(text_button("cancel-abort-merge", tr("取消", "Cancel"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ))
                    .child(
                        danger_button("confirm-abort-merge", tr("中止合并", "Abort merge"), enabled).when(
                            enabled,
                            |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    view.dispatch_repo_op(
                                        RepoOpAction::AbortMerge {
                                            status: status.clone(),
                                        },
                                        cx,
                                    );
                                }))
                            },
                        ),
                    ),
            )
    }

    pub(super) fn abort_revert_dialog(
        &self,
        status: &Arc<RevertStatus>,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.daily_can_write() && self.active_worktree() == Some(status.worktree());
        let status = status.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr("中止 Revert", "Abort revert")))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&status.worktree().root)
                    .display()
                    .to_string(),
            ))
            .child(review_detail(
                tr("进行中提交", "Commit in progress"),
                format!(
                    "{}  {}",
                    short_oid(status.revert_head()),
                    status.commit_subject()
                ),
            ))
            .child(
                div()
                    .text_color(rgb(theme().muted))
                    .child(tr("中止将清除 REVERT_HEAD，并恢复 Revert 开始前的索引和工作区状态。", "Aborting removes REVERT_HEAD and restores the index and working tree to how they were before the revert.")),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(text_button("cancel-abort-revert", tr("取消", "Cancel"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ))
                    .child(
                        danger_button("confirm-abort-revert", tr("中止 Revert", "Abort revert"), enabled).when(
                            enabled,
                            |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    view.dispatch_repo_op(
                                        RepoOpAction::AbortRevert {
                                            status: status.clone(),
                                        },
                                        cx,
                                    );
                                }))
                            },
                        ),
                    ),
            )
    }

    pub(super) fn open_delete_tag_dialog(
        &mut self,
        target: WorktreeTarget,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() || self.active_worktree() != Some(&target) {
            return;
        }
        self.open_confirmation(
            Dialog::DeleteTag(DeleteTagDialog { target, name }),
            window,
            cx,
        );
    }

    pub(super) fn delete_tag_dialog(
        &self,
        dialog: &DeleteTagDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.daily_can_write() && self.active_worktree() == Some(&dialog.target);
        let target = dialog.target.clone();
        let name = dialog.name.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr("确认删除本地标签", "Delete Local Tag")))
            .child(review_detail(tr("标签名称", "Tag"), dialog.name.clone()))
            .child(div().text_size(px(12.)).text_color(rgb(theme().muted)).child(tr(
                "此操作仅删除本地标签引用（git tag -d），不会删除远端服务器上的同名标签。",
                "This deletes the local tag ref (git tag -d) only; remote tags are unaffected.",
            )))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-delete-tag", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        danger_button(
                            "confirm-delete-tag",
                            tr("确认删除标签", "Delete Tag"),
                            enabled,
                        )
                        .when(enabled, |btn| {
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.close_overlay(window, cx);
                                view.dispatch_repo_op(
                                    RepoOpAction::DeleteTag {
                                        target: target.clone(),
                                        name: name.clone(),
                                    },
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn create_tag_dialog(&self, form: &TagForm, cx: &mut Context<Self>) -> Div {
        let enabled = self.daily_can_write() && self.active_worktree() == Some(&form.target);
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(
                cx.listener(|view, _: &Confirm, window, cx| view.submit_create_tag(window, cx)),
            )
            .child(dialog_heading(tr("新建标签", "Create Tag")))
            .child(review_detail(
                tr("目标提交", "Target commit"),
                short_oid(&form.oid).to_owned(),
            ))
            .child(form.name_input.clone())
            .child(form.message_input.clone())
            .children(
                form.error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(self.review_buttons(
                "confirm-create-tag",
                tr("创建标签", "Create Tag"),
                enabled,
                Self::submit_create_tag,
                cx,
            ))
    }

    fn submit_create_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daily_can_write() {
            return;
        }
        let active_target = self.active_worktree().cloned();
        let Some(Overlay::Dialog(Dialog::CreateTag(form))) = &mut self.overlay else {
            return;
        };
        if active_target.as_ref() != Some(&form.target) {
            return;
        }
        let name_field = form.name_input.read(cx);
        if name_field.is_composing() || form.message_input.read(cx).is_composing() {
            return;
        }
        let name = name_field.text().trim().to_owned();
        if name.is_empty() {
            form.error = Some(tr("请输入标签名称", "Enter a tag name").into());
            form.name_input.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let msg = form.message_input.read(cx).text().trim().to_owned();
        let action = RepoOpAction::CreateTag {
            target: form.target.clone(),
            oid: form.oid.clone(),
            name,
            message: (!msg.is_empty()).then_some(msg),
        };
        self.close_overlay(window, cx);
        self.dispatch_repo_op(action, cx);
    }

    pub(super) fn create_branch_at_dialog(
        &self,
        form: &BranchAtForm,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled = self.daily_can_write() && self.active_worktree() == Some(&form.target);
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(
                cx.listener(|view, _: &Confirm, window, cx| {
                    view.submit_create_branch_at(window, cx)
                }),
            )
            .child(dialog_heading(tr(
                "从此提交新建分支",
                "Create Branch from Commit",
            )))
            .child(review_detail(
                tr("起点提交", "Start commit"),
                format!("{}  {}", short_oid(&form.start_oid), form.start_subject),
            ))
            .child(form.input.clone())
            .child(
                div()
                    .id("checkout-branch-at")
                    .role(Role::CheckBox)
                    .aria_label(tr("创建后切换", "Checkout after creation"))
                    .aria_toggled(if form.checkout {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(3.))
                    .px(px(4.))
                    .py(px(3.))
                    .child(check_indicator(form.checkout))
                    .child(tr("创建后切换", "Checkout after creation"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(Overlay::Dialog(Dialog::CreateBranchAt(form))) =
                            &mut view.overlay
                        {
                            form.checkout = !form.checkout;
                            cx.notify();
                        }
                    })),
            )
            .children(
                form.error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(self.review_buttons(
                "confirm-branch-at",
                if form.checkout {
                    tr("创建并切换", "Create & Checkout")
                } else {
                    tr("创建分支", "Create Branch")
                },
                enabled,
                Self::submit_create_branch_at,
                cx,
            ))
    }

    fn submit_create_branch_at(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daily_can_write() {
            return;
        }
        let active_target = self.active_worktree().cloned();
        let Some(Overlay::Dialog(Dialog::CreateBranchAt(form))) = &mut self.overlay else {
            return;
        };
        if active_target.as_ref() != Some(&form.target) {
            return;
        }
        let input = form.input.read(cx);
        if input.is_composing() {
            return;
        }
        let name = input.text().trim().to_owned();
        if name.is_empty() {
            form.error = Some(tr("请输入分支名称", "Enter a branch name").into());
            form.input.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let action = RepoOpAction::CreateBranchAt {
            target: form.target.clone(),
            name,
            start_oid: form.start_oid.clone(),
            checkout: form.checkout,
        };
        self.close_overlay(window, cx);
        self.dispatch_repo_op(action, cx);
    }

    pub(super) fn rename_branch_dialog(
        &self,
        form: &RenameBranchForm,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled =
            self.daily_can_write() && self.active_worktree() == Some(form.snapshot.worktree());
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(
                cx.listener(|view, _: &Confirm, window, cx| view.submit_rename_branch(window, cx)),
            )
            .child(dialog_heading(tr("重命名本地分支", "Rename Local Branch")))
            .child(review_detail(
                tr("当前名称", "Current name"),
                form.current_name.clone(),
            ))
            .child(form.input.clone())
            .children(
                form.error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(self.review_buttons(
                "confirm-rename-branch",
                tr("保存新名称", "Rename Branch"),
                enabled,
                Self::submit_rename_branch,
                cx,
            ))
    }

    fn submit_rename_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daily_can_write() {
            return;
        }
        let active_target = self.active_worktree().cloned();
        let Some(Overlay::Dialog(Dialog::RenameBranch(form))) = &mut self.overlay else {
            return;
        };
        if active_target.as_ref() != Some(form.snapshot.worktree()) {
            return;
        }
        let input = form.input.read(cx);
        if input.is_composing() {
            return;
        }
        let new_name = input.text().trim().to_owned();
        if new_name.is_empty() {
            form.error = Some(tr("请输入新的分支名称", "Enter a new branch name").into());
            form.input.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let action = RepoOpAction::RenameBranch {
            snapshot: form.snapshot.clone(),
            reference: form.reference.clone(),
            new_name,
        };
        self.close_overlay(window, cx);
        self.dispatch_repo_op(action, cx);
    }

    pub(super) fn delete_branch_dialog(
        &self,
        form: &DeleteBranchForm,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled =
            self.daily_can_write() && self.active_worktree() == Some(form.snapshot.worktree());
        let snapshot = form.snapshot.clone();
        let reference = form.reference.clone();
        let force = form.force;
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(if is_zh() { format!("删除分支 “{}”", form.name) } else { format!("Delete branch '{}'", form.name) }))
            .child(
                div()
                    .text_color(rgb(theme().muted))
                    .child(tr("默认执行安全删除（-d），若该分支包含未合并提交会被 Git 阻止。", "By default this is a safe delete (-d). Git blocks it if the branch has unmerged commits.")),
            )
            .child(
                div()
                    .id("force-delete-branch")
                    .role(Role::CheckBox)
                    .aria_label(tr("强制删除", "Force delete"))
                    .aria_toggled(if force { Toggled::True } else { Toggled::False })
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .rounded(px(4.))
                    .px(px(4.))
                    .py(px(3.))
                    .hover(|row| row.bg(rgb(theme().hover)))
                    .child(check_indicator(force))
                    .child(
                        div()
                            .text_color(rgb(if force { theme().error } else { theme().text }))
                            .child(tr("强制删除（-D，丢弃未合并提交引用）", "Force delete (-D, drops unmerged commits)")),
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(Overlay::Dialog(Dialog::DeleteBranch(form))) = &mut view.overlay
                        {
                            form.force = !form.force;
                            cx.notify();
                        }
                    })),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(text_button("cancel-delete-branch", tr("取消", "Cancel"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ))
                    .child(
                        danger_button(
                            "confirm-delete-branch",
                            if force {
                                tr("强制删除分支", "Force delete branch")
                            } else {
                                tr("删除分支", "Delete branch")
                            },
                            enabled,
                        )
                        .when(enabled, |btn| {
                            btn.on_click(cx.listener(move |view, _, window, cx| {
                                view.close_overlay(window, cx);
                                view.dispatch_repo_op(
                                    RepoOpAction::DeleteBranch {
                                        snapshot: snapshot.clone(),
                                        reference: reference.clone(),
                                        force,
                                    },
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn open_resolve_conflict_dialog(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        let custom_input = cx
            .new(|cx| TextField::multiline(tr("编辑最终合并结果…", "Edit the merge result…"), cx));
        cx.subscribe(
            &custom_input,
            |_, _, _: &super::text_field::Changed, cx: &mut Context<Self>| cx.notify(),
        )
        .detach();
        self.open_confirmation(
            Dialog::ResolveConflict(ResolveConflictDialog {
                target: target.clone(),
                path: path.clone(),
                custom_mode: false,
                custom_seeded: false,
                show_base: false,
                custom_input,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::OpenConflict { target, path }, cx);
    }

    pub(super) fn open_rollback_dialog(
        &mut self,
        head: ChangesHead,
        side: DiffSide,
        file: FileChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_rollback_files_dialog(head, vec![(side, file)], window, cx);
    }

    pub(super) fn open_rollback_files_dialog(
        &mut self,
        head: ChangesHead,
        files: Vec<(DiffSide, FileChange)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() || files.is_empty() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::RollbackFile(RollbackDialog {
                target,
                head,
                files,
            }),
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_amend_dialog(
        &mut self,
        snapshot: Arc<ChangesSnapshot>,
        head: ChangesHead,
        head_oid: String,
        scope: CommitScope,
        scope_summary: String,
        message: String,
        options: CommitOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_start_repo_op() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        self.open_confirmation(
            Dialog::AmendCommit(AmendDialog {
                target,
                snapshot,
                head,
                head_oid,
                scope,
                scope_summary,
                message,
                options,
            }),
            window,
            cx,
        );
    }

    pub(super) fn resolve_conflict_dialog(
        &self,
        dialog: &ResolveConflictDialog,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.workspace.repo_ops;
        let current = self.active_worktree() == Some(&dialog.target);
        let conflict = state
            .conflict
            .as_ref()
            .filter(|c| current && c.worktree() == &dialog.target && c.path == dialog.path)
            .cloned();
        let writable = self.daily_can_write() && conflict.is_some();
        let pane_h = if dialog.custom_mode {
            (viewport_height * 0.25).clamp(px(130.), px(230.))
        } else {
            (viewport_height * 0.44).clamp(px(180.), px(420.))
        };

        let (op_label, content) = match &conflict {
            Some(c) => {
                let both_text = c.yours.as_ref().is_some_and(|s| !s.binary)
                    && c.theirs.as_ref().is_some_and(|s| !s.binary);
                let c_yours = c.clone();
                let c_theirs = c.clone();
                let c_both_y = c.clone();
                let c_both_t = c.clone();
                let c_custom = c.clone();
                let custom_input = dialog.custom_input.clone();
                let can_edit = c.editable_working_copy().is_some();
                let seed_conflict = c.clone();
                let custom_mode = dialog.custom_mode;
                let remaining =
                    githalo::conflict_ops::unresolved_blocks(custom_input.read(cx).text());
                let input_for_save = custom_input.clone();
                let base_label = if dialog.show_base {
                    tr("收起共同基准", "Hide base")
                } else {
                    tr("查看共同基准", "Show base")
                };
                let base_controls = div().flex().items_center().gap(px(8.))
                    .child(text_button("conflict-base", base_label, false).aria_expanded(dialog.show_base)
                        .on_click(cx.listener(|view,_,_,cx| {
                            if let Some(Overlay::Dialog(Dialog::ResolveConflict(dialog))) = &mut view.overlay {
                                dialog.show_base = !dialog.show_base;
                                cx.notify();
                            }
                        })))
                    .when(!can_edit, |row| row.child(div().text_color(rgb(theme().warning)).child(
                        tr("仅供预览。可采用一侧的完整文件，或外部编辑后暂存。", "Preview only. Accept a complete side, or edit externally and stage the file."))));
                let body = div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(base_controls)
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .min_w_0()
                            .when(dialog.show_base, |r|r.child(conflict_pane(
                                "conflict-pane-base",
                                tr("共同基准（Base）","Common ancestor"),
                                theme().subtle,
                                theme().border,
                                c.base.as_ref(),
                                pane_h,
                            )))
                            .child(conflict_pane(
                                "conflict-pane-yours",
                                &c.yours_label,
                                theme().success,
                                theme().success_border,
                                c.yours.as_ref(),
                                pane_h,
                            ))
                            .child(conflict_pane(
                                "conflict-pane-theirs",
                                &c.theirs_label,
                                theme().remote_text,
                                theme().remote_border,
                                c.theirs.as_ref(),
                                pane_h,
                            )),
                    )
                    .when(custom_mode && can_edit, |panel| {
                        panel.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(6.))
                                .p(px(8.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme().accent_border))
                                .bg(rgb(theme().card))
                                .child(div().flex().flex_wrap().items_center().gap(px(6.))
                                    .child(div().font_weight(FontWeight::SEMIBOLD).child(if is_zh(){format!("合并结果 · 剩余 {remaining} 处冲突")}else{format!("Merge result · {remaining} unresolved")}))
                                    .child(div().flex_1())
                                    .children([
                                        ("block-current",tr("当前块用本地","Use current block"),githalo::conflict_ops::BlockChoice::Current),
                                        ("block-incoming",tr("当前块用传入","Use incoming block"),githalo::conflict_ops::BlockChoice::Incoming),
                                        ("block-both",tr("当前块保留双方","Keep both in block"),githalo::conflict_ops::BlockChoice::Both),
                                    ].into_iter().map(|(id,label,choice)| {
                                        let input=custom_input.clone();
                                        command_button(id,label,false,remaining>0 && writable).when(remaining>0&&writable,|btn|btn.on_click(cx.listener(move |_, _, window, cx|{
                                            let next=githalo::conflict_ops::choose_next_block(input.read(cx).text(),choice);
                                            if let Some(next)=next {input.update(cx,|f,cx|f.replace_merge_result(next, window, cx));}
                                        })))
                                    })))
                                .child(custom_input.clone())
                                .child(
                                    div().flex().justify_end().child(
                                        command_button(
                                            "save-custom-conflict",
                                            tr("保存结果并标记为已解决","Save result and mark resolved"),
                                            true,
                                            writable && can_edit && remaining==0,
                                        )
                                        .when(
                                            writable && can_edit && remaining==0,
                                            |btn| {
                                                btn.on_click(cx.listener(
                                                    move |view, _, window, cx| {
                                                        let content = input_for_save
                                                            .read(cx)
                                                            .text()
                                                            .to_owned();
                                                        view.dispatch_repo_op(
                                                            RepoOpAction::ResolveConflict {
                                                                conflict: c_custom.clone(),
                                                                strategy:
                                                                    ConflictStrategy::CustomContent(
                                                                        content,
                                                                    ),
                                                            },
                                                            cx,
                                                        );
                                                        view.dismiss_overlay_after_submit(
                                                            window, cx,
                                                        );
                                                    },
                                                ))
                                            },
                                        ),
                                    ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                command_button(
                                    "resolve-accept-yours",
                                    if c.yours.is_some() {
                                        tr("采用本地（Yours）", "Use yours")
                                    } else {
                                        tr("按本地删除文件（Yours）", "Delete file (yours)")
                                    },
                                    !custom_mode,
                                    writable,
                                )
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(move |view, _, window, cx| {
                                        view.dispatch_repo_op(
                                            RepoOpAction::ResolveConflict {
                                                conflict: c_yours.clone(),
                                                strategy: ConflictStrategy::AcceptYours,
                                            },
                                            cx,
                                        );
                                        view.dismiss_overlay_after_submit(window, cx);
                                    }))
                                }),
                            )
                            .child(
                                command_button(
                                    "resolve-accept-theirs",
                                    if c.theirs.is_some() {
                                        tr("采用传入（Theirs）", "Use theirs")
                                    } else {
                                        tr("按传入删除文件（Theirs）", "Delete file (theirs)")
                                    },
                                    false,
                                    writable,
                                )
                                .when(writable, |btn| {
                                    btn.on_click(cx.listener(move |view, _, window, cx| {
                                        view.dispatch_repo_op(
                                            RepoOpAction::ResolveConflict {
                                                conflict: c_theirs.clone(),
                                                strategy: ConflictStrategy::AcceptTheirs,
                                            },
                                            cx,
                                        );
                                        view.dismiss_overlay_after_submit(window, cx);
                                    }))
                                }),
                            )
                            .when(both_text, |row| {
                                row.child(
                                    command_button(
                                        "resolve-both-yours-first",
                                        tr("保留双方（先本地）","Keep both (current first)"),
                                        false,
                                        writable,
                                    )
                                    .when(writable, |btn| {
                                        btn.on_click(cx.listener(move |view, _, window, cx| {
                                            view.dispatch_repo_op(
                                                RepoOpAction::ResolveConflict {
                                                    conflict: c_both_y.clone(),
                                                    strategy: ConflictStrategy::KeepBothYoursFirst,
                                                },
                                                cx,
                                            );
                                            view.dismiss_overlay_after_submit(window, cx);
                                        }))
                                    }),
                                )
                                .child(
                                    command_button(
                                        "resolve-both-theirs-first",
                                        tr("保留双方（先传入）","Keep both (incoming first)"),
                                        false,
                                        writable,
                                    )
                                    .when(writable, |btn| {
                                        btn.on_click(cx.listener(move |view, _, window, cx| {
                                            view.dispatch_repo_op(
                                                RepoOpAction::ResolveConflict {
                                                    conflict: c_both_t.clone(),
                                                    strategy: ConflictStrategy::KeepBothTheirsFirst,
                                                },
                                                cx,
                                            );
                                            view.dismiss_overlay_after_submit(window, cx);
                                        }))
                                    }),
                                )
                            })
                            .when(can_edit, |row| {
                                row.child(
                                    command_button(
                                        "toggle-custom-conflict-editor",
                                        if custom_mode {
                                            tr("收起编辑器","Hide editor")
                                        } else {
                                            tr("手动编辑结果…","Edit merge result…")
                                        },
                                        false,
                                        writable,
                                    )
                                    .when(writable, |btn| {
                                        btn.on_click(cx.listener(move |view, _, window, cx| {
                                            if let Some(Overlay::Dialog(Dialog::ResolveConflict(
                                                d,
                                            ))) = &mut view.overlay
                                            {
                                                d.custom_mode = !d.custom_mode;
                                                if d.custom_mode {
                                                    if !d.custom_seeded {
                                                        d.custom_seeded=true;
                                                        let seed=seed_conflict.editable_working_copy().unwrap_or_default().to_owned();
                                                        d.custom_input.update(cx, |f, cx| {
                                                            f.set_text(seed, cx)
                                                        });
                                                    }
                                                    d.custom_input
                                                        .focus_handle(cx)
                                                        .focus(window, cx);
                                                }
                                                cx.notify();
                                            }
                                        }))
                                    }),
                                )
                            })
                            .child(div().flex_1())
                            .child(
                                text_button("cancel-resolve-conflict", tr("关闭", "Close"), false).on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.close_overlay(window, cx)
                                    }),
                                ),
                            ),
                    );
                (c.operation_label.clone(), body)
            }
            None => (
                tr("三方解冲突", "3-way conflict resolution").to_owned(),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div().text_color(rgb(theme().subtle)).child(
                            if state.conflict_loading {
                                tr(
                                    "正在读取 Base / Yours / Theirs 三方内容…",
                                    "Loading base, yours and theirs…",
                                )
                            } else {
                                state.error.as_deref().unwrap_or(tr(
                                    "无法读取该冲突文件",
                                    "Could not read this conflicted file",
                                ))
                            }
                            .to_owned(),
                        ),
                    )
                    .child(div().flex().justify_end().child(
                        text_button("close-conflict-loading", tr("关闭", "Close"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )),
            ),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(dialog_heading(tr("三方冲突解决", "Resolve conflict")))
                    .child(pill(
                        op_label,
                        theme().danger_bg,
                        theme().danger_border,
                        theme().error,
                    ))
                    .child(
                        elide(dialog.path.display().to_string())
                            .flex_1()
                            .text_color(rgb(theme().muted)),
                    ),
            )
            .child(content)
    }

    pub(super) fn rollback_dialog(&self, dialog: &RollbackDialog, cx: &mut Context<Self>) -> Div {
        let enabled = self.daily_can_write()
            && self.active_worktree() == Some(&dialog.target)
            && !dialog.files.is_empty();
        let target = dialog.target.clone();
        let head = dialog.head.clone();
        let files = dialog.files.clone();
        let count = files.len();

        let has_staged = files.iter().any(|(side, _)| *side == DiffSide::Staged);
        let has_untracked = files.iter().any(|(side, f)| {
            *side == DiffSide::Unstaged && matches!(f.kind, ChangeKind::Untracked)
        });
        let has_staged_added = files
            .iter()
            .any(|(side, f)| *side == DiffSide::Staged && matches!(f.kind, ChangeKind::Added));

        let desc: String = if count == 1 {
            let (side, file) = &files[0];
            match side {
                DiffSide::Unstaged => {
                    if matches!(file.kind, ChangeKind::Untracked) {
                        tr(
                            "该未跟踪文件将被从工作区磁盘永久删除，操作不可撤销。",
                            "This untracked file will be permanently deleted from disk.",
                        )
                        .to_owned()
                    } else {
                        tr(
                            "将丢弃该文件在工作区中的未暂存修改，恢复到当前暂存区内容。",
                            "Unstaged changes in this file will be discarded and restored from Index.",
                        )
                        .to_owned()
                    }
                }
                DiffSide::Staged => tr(
                    "将重置该文件的暂存区与工作区改动，恢复到当前 HEAD 状态（新增文件将被移除）。",
                    "Both staged and working-tree changes for this file will be reset to HEAD (newly added files will be removed).",
                )
                .to_owned(),
            }
        } else if has_staged && (has_staged_added || has_untracked) {
            if is_zh() {
                format!(
                    "将回滚这 {count} 个文件的改动至 HEAD 状态；其中新暂存或未跟踪文件将被从磁盘移除，操作不可撤销。"
                )
            } else {
                format!(
                    "Rollback {count} files to HEAD; newly staged or untracked files will be permanently removed from disk."
                )
            }
        } else if has_staged {
            if is_zh() {
                format!("将重置这 {count} 个文件的暂存区与工作区改动，恢复到当前 HEAD 状态。")
            } else {
                format!(
                    "Reset both staged and working-tree changes for {count} files back to HEAD."
                )
            }
        } else if has_untracked {
            if is_zh() {
                format!("将回滚这 {count} 个文件，其中未跟踪文件将被从磁盘永久删除，操作不可撤销。")
            } else {
                format!(
                    "Rollback {count} files; untracked files will be permanently deleted from disk."
                )
            }
        } else if is_zh() {
            format!("将丢弃这 {count} 个文件在工作区中的未暂存修改，恢复到当前暂存区内容。")
        } else {
            format!("Discard unstaged working-tree edits in {count} files and restore from Index.")
        };

        let confirm_label = if count <= 1 {
            tr("确认回滚", "Rollback").to_owned()
        } else if is_zh() {
            format!("确认回滚 ({count})")
        } else {
            format!("Rollback ({count})")
        };

        let target_block: AnyElement = if count == 1 {
            review_detail(
                tr("目标文件", "Target file"),
                files[0].1.path.display().to_string(),
            )
            .into_any_element()
        } else {
            let preview_cap = 120usize;
            let mut list = div()
                .id("rollback-files-list")
                .max_h(px(196.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.))
                .p(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().card));
            for (side, file) in files.iter().take(preview_cap) {
                let (badge, badge_color) = match &file.kind {
                    ChangeKind::Added => ("A", theme().success),
                    ChangeKind::Deleted => ("D", theme().error),
                    ChangeKind::Modified => ("M", theme().link),
                    ChangeKind::Renamed => ("R", theme().remote_text),
                    ChangeKind::Copied => ("C", theme().remote_text),
                    ChangeKind::TypeChanged => ("T", theme().warning),
                    ChangeKind::Untracked => ("U", theme().untracked_fg),
                    ChangeKind::Conflicted(_) => ("!", theme().error),
                };
                let side_tag = match side {
                    DiffSide::Staged => tr("已暂存", "Staged"),
                    DiffSide::Unstaged => tr("未暂存", "Unstaged"),
                };
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(4.))
                        .py(px(1.5))
                        .text_size(px(11.5))
                        .child(
                            div()
                                .w(px(14.))
                                .flex_shrink_0()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(badge_color))
                                .child(badge),
                        )
                        .child(
                            elide(file.path.display().to_string())
                                .flex_1()
                                .text_color(rgb(theme().text)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(rgb(theme().subtle))
                                .child(side_tag),
                        ),
                );
            }
            if count > preview_cap {
                let rest = count - preview_cap;
                list = list.child(
                    div()
                        .px(px(4.))
                        .py(px(2.))
                        .text_size(px(11.))
                        .text_color(rgb(theme().subtle))
                        .child(if is_zh() {
                            format!("… 以及其余 {rest} 个文件")
                        } else {
                            format!("… and {rest} more files")
                        }),
                );
            }
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(rgb(theme().muted))
                        .child(if is_zh() {
                            format!("目标文件（共 {count} 个）")
                        } else {
                            format!("Target files ({count})")
                        }),
                )
                .child(list)
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr(
                "回滚本地改动（Rollback）",
                "Rollback Changes",
            )))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&dialog.target.root)
                    .display()
                    .to_string(),
            ))
            .child(target_block)
            .child(
                div()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(theme().danger_border))
                    .bg(rgb(theme().danger_bg))
                    .text_size(px(11.5))
                    .text_color(rgb(theme().error))
                    .child(desc),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-rollback", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        danger_button("confirm-rollback", confirm_label, enabled).when(
                            enabled,
                            |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    if files.len() == 1 {
                                        let (side, file) = files[0].clone();
                                        view.dispatch_repo_op(
                                            RepoOpAction::RollbackFile {
                                                target: target.clone(),
                                                head: head.clone(),
                                                side,
                                                file,
                                            },
                                            cx,
                                        );
                                    } else {
                                        view.dispatch_repo_op(
                                            RepoOpAction::RollbackFiles {
                                                target: target.clone(),
                                                head: head.clone(),
                                                files: files.clone(),
                                            },
                                            cx,
                                        );
                                    }
                                }))
                            },
                        ),
                    ),
            )
    }

    pub(super) fn amend_dialog(&self, dialog: &AmendDialog, cx: &mut Context<Self>) -> Div {
        let enabled = self.can_start_repo_op() && self.active_worktree() == Some(&dialog.target);
        let target = dialog.target.clone();
        let snapshot = dialog.snapshot.clone();
        let head_oid = dialog.head_oid.clone();
        let scope = dialog.scope.clone();
        let message = dialog.message.clone();
        let options = dialog.options;
        let branch = branch_label(
            dialog.head.branch_ref.as_deref(),
            dialog.head.oid.as_deref(),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(tr(
                "确认 Amend（修改最近提交）",
                "Confirm Amend Commit",
            )))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&dialog.target.root).display().to_string(),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .w(super::operations::detail_label_width())
                            .flex_shrink_0()
                            .text_color(rgb(theme().muted))
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr("目标分支", "Target branch")),
                    )
                    .child(pill(branch, theme().accent_bg, theme().accent_border, theme().link))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(theme().subtle))
                            .child(format!(
                                "{} {}",
                                tr("原 HEAD", "Previous HEAD"),
                                short_oid(&dialog.head_oid)
                            )),
                    ),
            )
            .child(review_detail(
                tr("纳入变更", "Included changes"),
                dialog.scope_summary.clone(),
            ))
            .child(review_detail(
                tr("提交说明", "Commit message"),
                dialog.message.clone(),
            ))
            .child(div().text_size(px(11.5)).text_color(rgb(theme().muted)).child(tr(
                "Amend 会用上述纳入变更与新提交说明替换最近一次提交（会改写本地提交 ID），未选中的已暂存内容会保留在暂存区。",
                "Amend replaces the last commit with the included changes and message (rewriting commit ID). Unselected staged changes remain in the index.",
            )))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(text_button("cancel-amend", tr("取消", "Cancel"), false).on_click(
                        cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                    ))
                    .child(
                        command_button("confirm-amend", tr("确认 Amend", "Amend Commit"), true, enabled)
                            .when(enabled, |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    view.clear_amend_flag();
                                    view.dispatch_repo_op(
                                        RepoOpAction::AmendCommit {
                                            target: target.clone(),
                                            snapshot: snapshot.clone(),
                                            head_oid: head_oid.clone(),
                                            scope: scope.clone(),
                                            message: message.clone(),
                                            options,
                                        },
                                        cx,
                                    );
                                }))
                            }),
                    ),
            )
    }
}

fn conflict_pane(
    id: &'static str,
    title: &str,
    title_color: u32,
    border: u32,
    side: Option<&ConflictSide>,
    height: Pixels,
) -> Div {
    let body = match side {
        Some(side) => div()
            .id(id)
            .h(height)
            .overflow_y_scroll()
            .p(px(8.))
            .text_size(px(githalo::code_style::font_size_px()))
            .line_height(px(githalo::code_style::row_height_px()))
            .font_family(crate::ui::history::code_font())
            .text_color(rgb(if side.binary {
                theme().subtle
            } else {
                theme().text
            }))
            .child(side.content.clone())
            .into_any_element(),
        None => div()
            .h(height)
            .flex()
            .items_center()
            .justify_center()
            .p(px(12.))
            .text_size(px(11.5))
            .text_color(rgb(theme().subtle))
            .child(tr(
                "此侧无内容（文件未存在或已删除）",
                "Nothing on this side (file missing or deleted)",
            ))
            .into_any_element(),
    };
    div()
        .flex_1()
        .min_w_0()
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(border))
        .bg(rgb(theme().panel))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(8.))
                .py(px(5.))
                .border_b_1()
                .border_color(rgb(theme().border))
                .bg(rgb(theme().card))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(title_color))
                .child(title.to_owned()),
        )
        .child(body)
}

fn short_branch_label(reference: Option<&std::ffi::OsStr>, oid: Option<&str>) -> String {
    reference
        .map(|reference| {
            let text = reference.to_string_lossy();
            text.strip_prefix("refs/heads/").unwrap_or(&text).to_owned()
        })
        .unwrap_or_else(|| {
            oid.map_or_else(
                || tr("分离 HEAD", "Detached HEAD").into(),
                |oid| {
                    if is_zh() {
                        format!("分离 HEAD ({})", short_oid(oid))
                    } else {
                        format!("Detached HEAD ({})", short_oid(oid))
                    }
                },
            )
        })
}

fn short_oid(oid: &str) -> &str {
    oid.get(..8).unwrap_or(oid)
}
