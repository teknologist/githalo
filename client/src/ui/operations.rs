use std::ffi::{OsStr, OsString};
use std::sync::Arc;

use githalo::branch_ops::{
    BranchSnapshot, LocalBranch, PullStrategy, PushOptions, RemoteOperation, RemotePreview,
};
use githalo::i18n::{is_zh, tr};
use githalo::workspace::{DailyAction, DailyReview, RepoOpAction, ReviewKind};
use githalo::worktree::WorktreeTarget;
use gpui::{
    AnyElement, Context, Div, Entity, Focusable, FontWeight, ListHorizontalSizingBehavior, Pixels,
    Point, Role, SharedString, Toggled, Window, div, prelude::*, px, rgb, uniform_list,
};

use super::components::*;
use super::daily::{check_indicator, path_label};
use super::overlay::{Dialog, MenuKind, Overlay, dialog_heading, menu_item, menu_rule};
use super::{Confirm, DesktopView, TextField};

#[derive(Clone)]
pub(super) enum ReviewDialog {
    Commit {
        push_after: bool,
    },
    Pull {
        strategy: PullStrategy,
        branch_ref: Option<OsString>,
    },
    Push {
        force_with_lease: bool,
        up_to: Option<(String, String)>,
        branch_ref: Option<OsString>,
    },
}

fn branch_matches_preview(expected: Option<&OsStr>, preview: &RemotePreview) -> bool {
    match expected {
        Some(reference) => preview.branch_ref() == reference,
        None => preview.is_current_branch(),
    }
}

impl ReviewDialog {
    fn title(&self) -> &'static str {
        match self {
            Self::Commit { push_after: true } => tr("确认提交并推送", "Confirm Commit & Push"),
            Self::Commit { push_after: false } => tr("确认提交", "Confirm Commit"),
            Self::Pull {
                branch_ref: Some(_),
                ..
            } => tr("快进拉取分支", "Fast-Forward Branch"),
            Self::Pull { .. } => tr("拉取预览", "Pull preview"),
            Self::Push {
                force_with_lease: true,
                ..
            } => tr(
                "确认强制推送（--force-with-lease）",
                "Confirm Force Push (--force-with-lease)",
            ),
            Self::Push { up_to: Some(_), .. } => tr("推送至此提交", "Push Up To Commit"),
            Self::Push { .. } => tr("推送预览", "Push preview"),
        }
    }

    fn confirm_label(&self) -> &'static str {
        match self {
            Self::Commit { push_after: true } => tr("提交并打开 Push", "Commit & Open Push"),
            Self::Commit { push_after: false } => tr("确认提交", "Commit"),
            Self::Pull {
                branch_ref: Some(_),
                ..
            } => tr("快进拉取", "Fast-Forward"),
            Self::Pull { .. } => tr("拉取", "Pull"),
            Self::Push {
                force_with_lease: true,
                ..
            } => tr("确认强制推送", "Force Push"),
            Self::Push { .. } => tr("推送", "Push"),
        }
    }

    fn matches(&self, target: &WorktreeTarget, review: &DailyReview) -> bool {
        match (self, &review.kind) {
            (Self::Commit { .. }, ReviewKind::Commit { preview, .. }) => {
                &preview.worktree == target
            }
            (Self::Pull { branch_ref, .. }, ReviewKind::Remote(preview)) => {
                preview.kind() == RemoteOperation::Pull
                    && preview.worktree() == target
                    && branch_matches_preview(branch_ref.as_deref(), preview)
            }
            (Self::Push { branch_ref, .. }, ReviewKind::Remote(preview)) => {
                preview.kind() == RemoteOperation::Push
                    && preview.worktree() == target
                    && branch_matches_preview(branch_ref.as_deref(), preview)
            }
            _ => false,
        }
    }
}

pub(super) struct BranchForm {
    snapshot: Arc<BranchSnapshot>,
    input: Entity<TextField>,
    checkout: bool,
    error: Option<SharedString>,
}

pub(super) struct SetUpstreamForm {
    pub(super) snapshot: Arc<BranchSnapshot>,
    pub(super) reference: OsString,
    pub(super) branch_name: String,
    pub(super) current_upstream: Option<String>,
    pub(super) input: Entity<TextField>,
    pub(super) error: Option<SharedString>,
}

impl DesktopView {
    pub(super) fn open_branches(
        &mut self,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.daily_can_write() {
            self.open_menu(MenuKind::Branches, anchor, window, cx);
            self.dispatch_daily(DailyAction::LoadBranches, cx);
        }
    }

    pub(super) fn branch_menu_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let daily = &self.workspace.daily;
        let snapshot = daily
            .branches
            .as_ref()
            .filter(|snapshot| Some(snapshot.worktree()) == self.active_worktree());
        if daily.branches_loading {
            return vec![menu_label(
                tr("正在读取本地分支…", "Loading local branches…"),
                None,
            )];
        }
        let Some(snapshot) = snapshot else {
            return vec![menu_label(
                daily
                    .error
                    .as_deref()
                    .unwrap_or(tr("暂未读取到本地分支", "No local branches loaded")),
                None,
            )];
        };
        let enabled = self.daily_can_write();
        let create_snapshot = snapshot.clone();
        let create = if enabled && snapshot.head_oid().is_some() {
            menu_item(
                "new-branch",
                tr("新建分支…", "New Branch…"),
                None,
                cx,
                move |view, _, window, cx| {
                    view.open_branch_form(create_snapshot.clone(), window, cx);
                },
            )
        } else {
            menu_label(
                tr("新建分支…", "New Branch…"),
                snapshot
                    .head_oid()
                    .is_none()
                    .then(|| tr("当前仓库尚无提交", "No commits yet").into()),
            )
        };
        let mut items = vec![
            create,
            menu_rule(),
            menu_label(tr("本地分支", "Local Branches"), None),
        ];
        const MAX_MENU_BRANCHES: usize = 120;
        let current = snapshot.branch_ref();
        let all_branches = snapshot.branches();
        for (index, branch) in all_branches.iter().take(MAX_MENU_BRANCHES).enumerate() {
            let label = branch.name.to_string_lossy().into_owned();
            let is_current = current == Some(branch.reference.as_os_str());
            let occupied_path = branch
                .worktree_path
                .as_ref()
                .filter(|path| *path != &snapshot.worktree().root);
            let occupied = occupied_path.is_some();
            let subtitle = if is_current {
                Some(tr("当前分支", "Current branch").into())
            } else if let Some(path) = occupied_path {
                Some(if is_zh() {
                    format!("已在 {} 中检出", path.display())
                } else {
                    format!("Checked out in {}", path.display())
                })
            } else {
                branch.upstream.as_ref().map(|upstream| {
                    format!("{}  {}", tr("上游", "Upstream"), upstream.to_string_lossy())
                })
            };
            let primary = if is_current {
                menu_label(format!("✓  {label}"), subtitle)
            } else if occupied || !enabled {
                menu_label(label.clone(), subtitle)
            } else {
                let snapshot = snapshot.clone();
                let reference = branch.reference.clone();
                menu_item(
                    ("switch-branch", index),
                    label.clone(),
                    subtitle,
                    cx,
                    move |view, _, window, cx| {
                        if view.daily_can_write()
                            && view.active_worktree() == Some(snapshot.worktree())
                        {
                            view.close_overlay(window, cx);
                            view.dispatch_daily(
                                DailyAction::SwitchBranch {
                                    snapshot: snapshot.clone(),
                                    reference: reference.clone(),
                                },
                                cx,
                            );
                        }
                    },
                )
            };
            let action_snapshot = snapshot.clone();
            let action_ref = branch.reference.clone();
            let action_name = label.clone();
            let row = div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(div().flex_1().min_w_0().child(primary))
                .when(enabled, |row| {
                    row.child(
                        icon_button(
                            ("branch-more", index),
                            Icon::More,
                            &if is_zh() {
                                format!("{label} 操作")
                            } else {
                                format!("{label} actions")
                            },
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.replace_menu(
                                MenuKind::BranchActions {
                                    snapshot: action_snapshot.clone(),
                                    reference: action_ref.clone(),
                                    name: action_name.clone(),
                                    is_current,
                                    occupied,
                                },
                                cx,
                            );
                        })),
                    )
                })
                .into_any_element();
            items.push(row);
        }
        if all_branches.len() > MAX_MENU_BRANCHES {
            let omitted = all_branches.len() - MAX_MENU_BRANCHES;
            items.push(menu_rule());
            items.push(menu_label(
                if is_zh() {
                    format!("另有 {omitted} 个分支未在菜单展开")
                } else {
                    format!("{omitted} more branches hidden")
                },
                Some(
                    tr(
                        "请在分支面板中搜索目标分支",
                        "Search for the branch in the Branches panel",
                    )
                    .to_owned(),
                ),
            ));
        }
        items
    }

    pub(super) fn branch_action_items(
        &self,
        snapshot: &Arc<BranchSnapshot>,
        reference: &OsStr,
        name: &str,
        is_current: bool,
        occupied: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut items = vec![
            menu_item(
                "back-to-branches",
                tr("← 返回分支列表", "← Back to Branches"),
                None,
                cx,
                |view, _, _, cx| {
                    view.replace_menu(MenuKind::Branches, cx);
                },
            ),
            menu_rule(),
            menu_label(
                name.to_owned(),
                is_current.then(|| tr("当前分支", "Current branch").into()),
            ),
        ];
        let enabled = self.daily_can_write() && self.active_worktree() == Some(snapshot.worktree());
        if enabled && !is_current && !occupied {
            let snap = snapshot.clone();
            let reference = reference.to_os_string();
            items.push(menu_item(
                "branch-action-switch",
                tr("切换到此分支", "Checkout Branch"),
                None,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.dispatch_daily(
                        DailyAction::SwitchBranch {
                            snapshot: snap.clone(),
                            reference: reference.clone(),
                        },
                        cx,
                    );
                },
            ));
        }
        if enabled && !is_current && self.can_start_repo_op() {
            let reference = reference.to_os_string();
            let rebase_ref = reference.clone();
            items.push(menu_item(
                "branch-action-merge",
                tr("合并到当前分支…", "Merge into Current…"),
                Some(if is_zh() {
                    format!("将 {name} 合并到当前 HEAD")
                } else {
                    format!("Merge {name} into current HEAD")
                }),
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.open_merge_dialog(reference.clone(), window, cx);
                },
            ));
            items.push(menu_item(
                "branch-action-rebase",
                tr("Rebase 当前分支到此分支…", "Rebase Current onto This…"),
                Some(if is_zh() {
                    format!("将当前分支提交重放到 {name} 之上")
                } else {
                    format!("Replay current commits onto {name}")
                }),
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.open_rebase_dialog(rebase_ref.clone(), window, cx);
                },
            ));
        }
        if enabled {
            let snap = snapshot.clone();
            let reference = reference.to_os_string();
            let current_name = name.to_owned();
            let up_snap = snapshot.clone();
            let up_ref = reference.clone();
            let up_name = current_name.clone();
            let branch_meta = snapshot.branches().iter().find(|b| b.reference == up_ref);
            let current_upstream = branch_meta.and_then(|b| b.upstream.as_ref()).map(|u| {
                let text = u.to_string_lossy();
                text.strip_prefix("refs/remotes/")
                    .unwrap_or(&text)
                    .to_owned()
            });
            let ahead = branch_meta.map_or(0, |b| b.ahead);
            let behind = branch_meta.map_or(0, |b| b.behind);
            let upstream_gone = branch_meta.is_some_and(|b| b.upstream_gone);
            if !occupied && let Some(up) = current_upstream.as_deref() {
                let pull_ref = (!is_current).then(|| up_ref.clone());
                let pull_label = if is_current {
                    tr("拉取（Pull）…", "Pull…")
                } else {
                    tr("快进拉取（Update）…", "Fast-Forward Update…")
                };
                let pull_sub = if upstream_gone {
                    if is_zh() {
                        format!("上游 '{up}' 已失效，需先调整上游配置")
                    } else {
                        format!("Upstream '{up}' is gone")
                    }
                } else if is_current {
                    if behind > 0 {
                        if is_zh() {
                            format!("从 '{up}' 拉取 · 落后 {behind} 个提交")
                        } else {
                            format!("Pull from '{up}' · {behind} behind")
                        }
                    } else if is_zh() {
                        format!("从 '{up}' 拉取更新")
                    } else {
                        format!("Pull from '{up}'")
                    }
                } else if behind > 0 {
                    if is_zh() {
                        format!("从 '{up}' 快进更新 · 落后 {behind} 个提交（不切换工作区）")
                    } else {
                        format!("Fast-forward from '{up}' · {behind} behind (no checkout)")
                    }
                } else if is_zh() {
                    format!("从 '{up}' 快进更新（不切换工作区）")
                } else {
                    format!("Fast-forward from '{up}' (without checkout)")
                };
                items.push(menu_item(
                    "branch-action-pull",
                    pull_label,
                    Some(pull_sub),
                    cx,
                    move |view, _, window, cx| {
                        view.close_overlay(window, cx);
                        view.prepare_remote_for_branch(
                            RemoteOperation::Pull,
                            pull_ref.clone(),
                            window,
                            cx,
                        );
                    },
                ));
            }
            let push_ref = (!is_current).then(|| up_ref.clone());
            let push_sub = if is_current {
                (ahead > 0).then(|| {
                    if is_zh() {
                        format!("领先 {ahead} 个提交待推送")
                    } else {
                        format!("{ahead} commit(s) ahead to push")
                    }
                })
            } else if ahead > 0 {
                Some(if is_zh() {
                    format!("推送 '{name}' · 领先 {ahead} 个提交（不切换工作区）")
                } else {
                    format!("Push '{name}' · {ahead} ahead (no checkout)")
                })
            } else {
                Some(if is_zh() {
                    format!("推送 '{name}' 到远端（不切换工作区）")
                } else {
                    format!("Push '{name}' to remote (without checkout)")
                })
            };
            items.push(menu_item(
                "branch-action-push",
                tr("推送（Push）…", "Push…"),
                push_sub,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.prepare_remote_for_branch(
                        RemoteOperation::Push,
                        push_ref.clone(),
                        window,
                        cx,
                    );
                },
            ));
            items.push(menu_rule());
            items.push(menu_item(
                "branch-action-upstream",
                tr("设置上游跟踪分支…", "Set Upstream Branch…"),
                current_upstream
                    .clone()
                    .map(|u| format!("{}{u}", tr("当前上游：", "Current: ")))
                    .or_else(|| {
                        Some(
                            tr(
                                "绑定或解除远端跟踪分支",
                                "Bind or unset remote tracking branch",
                            )
                            .into(),
                        )
                    }),
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.open_set_upstream_dialog(
                        up_snap.clone(),
                        up_ref.clone(),
                        up_name.clone(),
                        current_upstream.clone(),
                        window,
                        cx,
                    );
                },
            ));
            items.push(menu_item(
                "branch-action-rename",
                tr("重命名分支…", "Rename Branch…"),
                None,
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.open_rename_branch_dialog(
                        snap.clone(),
                        reference.clone(),
                        current_name.clone(),
                        window,
                        cx,
                    );
                },
            ));
        }
        if enabled && !is_current && !occupied {
            items.push(menu_rule());
            let snap = snapshot.clone();
            let reference = reference.to_os_string();
            let delete_name = name.to_owned();
            items.push(menu_item(
                "branch-action-delete",
                tr("删除分支…", "Delete Branch…"),
                Some(tr("支持安全删除或强制删除", "Safe delete or force delete").into()),
                cx,
                move |view, _, window, cx| {
                    view.close_overlay(window, cx);
                    view.open_delete_branch_dialog(
                        snap.clone(),
                        reference.clone(),
                        delete_name.clone(),
                        window,
                        cx,
                    );
                },
            ));
        }
        items
    }

    pub(super) fn open_branch_form(
        &mut self,
        snapshot: Arc<BranchSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_worktree() != Some(snapshot.worktree()) {
            return;
        }
        let input =
            cx.new(|cx| TextField::new(tr("分支名称", "Branch name"), String::new(), false, cx));
        self.open_confirmation(
            Dialog::NewBranch(BranchForm {
                snapshot,
                input: input.clone(),
                checkout: true,
                error: None,
            }),
            window,
            cx,
        );
        input.focus_handle(cx).focus(window, cx);
    }

    fn create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daily_can_write() {
            return;
        }
        let target = self.active_worktree().cloned();
        let Some(Overlay::Dialog(Dialog::NewBranch(form))) = &mut self.overlay else {
            return;
        };
        if target.as_ref() != Some(form.snapshot.worktree()) {
            form.error = Some(
                tr(
                    "选中的仓库已变更，请重新打开分支菜单",
                    "The selected repository changed. Reopen the branch menu.",
                )
                .into(),
            );
            cx.notify();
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
        let action = DailyAction::CreateBranch {
            snapshot: form.snapshot.clone(),
            name,
            checkout: form.checkout,
        };
        self.close_overlay(window, cx);
        self.dispatch_daily(action, cx);
    }

    pub(super) fn new_branch_dialog(&self, form: &BranchForm, cx: &mut Context<Self>) -> Div {
        let source = format!(
            "{}  {}",
            branch_label(form.snapshot.branch_ref(), form.snapshot.head_oid()),
            form.snapshot.head_oid().unwrap_or_default()
        );
        let current = self.active_worktree() == Some(form.snapshot.worktree());
        let enabled = current && self.daily_can_write();
        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(|view, _: &Confirm, window, cx| view.create_branch(window, cx)))
            .child(dialog_heading(tr("新建分支", "New branch")))
            .child(review_detail(
                tr("仓库", "Repository"),
                githalo::platform::display_path(&form.snapshot.worktree().root)
                    .display()
                    .to_string(),
            ))
            .child(review_detail(tr("起点", "Start point"), source))
            .child(form.input.clone())
            .child(
                div()
                    .id("checkout-new-branch")
                    .role(Role::CheckBox)
                    .aria_label(tr("创建后切换", "Switch after creating"))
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
                    .focus_visible(|row| row.bg(rgb(theme().hover)))
                    .child(check_indicator(form.checkout))
                    .child(tr("创建后切换", "Switch after creating"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(Overlay::Dialog(Dialog::NewBranch(form))) = &mut view.overlay {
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
                "create-branch",
                if form.checkout {
                    tr("创建并切换", "Create and switch")
                } else {
                    tr("创建分支", "Create branch")
                },
                enabled,
                Self::create_branch,
                cx,
            ))
    }

    pub(super) fn open_set_upstream_dialog(
        &mut self,
        snapshot: Arc<BranchSnapshot>,
        reference: OsString,
        branch_name: String,
        current_upstream: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = snapshot.worktree().clone();
        if self.active_worktree() != Some(&target) {
            return;
        }
        let initial = current_upstream.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            TextField::new(
                tr(
                    "远端分支（如 origin/main）",
                    "Remote branch (e.g. origin/main)",
                ),
                initial,
                true,
                cx,
            )
        });
        self.open_confirmation(
            Dialog::SetUpstream(SetUpstreamForm {
                snapshot,
                reference,
                branch_name,
                current_upstream,
                input: input.clone(),
                error: None,
            }),
            window,
            cx,
        );
        self.dispatch_repo_op(RepoOpAction::LoadRemoteBranches { target }, cx);
        input.focus_handle(cx).focus(window, cx);
    }

    fn confirm_set_upstream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.daily_can_write() {
            return;
        }
        let target = self.active_worktree().cloned();
        let Some(Overlay::Dialog(Dialog::SetUpstream(form))) = &mut self.overlay else {
            return;
        };
        if target.as_ref() != Some(form.snapshot.worktree()) {
            form.error = Some(
                tr(
                    "选中的仓库已变更，请重新打开",
                    "Selected repository changed; please reopen",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let field = form.input.read(cx);
        if field.is_composing() {
            return;
        }
        let upstream = field.text().trim().to_owned();
        if upstream.is_empty() {
            form.error = Some(
                tr(
                    "请输入远端分支名，或点击「解除上游」",
                    "Enter a remote branch name, or click Unset Upstream",
                )
                .into(),
            );
            form.input.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let snapshot = form.snapshot.clone();
        let reference = form.reference.clone();
        self.close_overlay(window, cx);
        self.dispatch_repo_op(
            RepoOpAction::SetBranchUpstream {
                snapshot,
                reference,
                upstream: Some(upstream),
            },
            cx,
        );
    }

    pub(super) fn set_upstream_dialog(
        &self,
        form: &SetUpstreamForm,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let enabled =
            self.daily_can_write() && self.active_worktree() == Some(form.snapshot.worktree());
        let remote_branches = self
            .workspace
            .repo_ops
            .remote_branches
            .as_ref()
            .filter(|(t, _)| t == form.snapshot.worktree())
            .map(|(_, list)| list.as_slice());
        let loading = self.workspace.repo_ops.remote_branches_loading;
        let unset_snap = form.snapshot.clone();
        let unset_ref = form.reference.clone();
        let has_upstream = form.current_upstream.is_some();

        let branch_chips = match remote_branches {
            _ if loading => div()
                .text_size(px(11.5))
                .text_color(rgb(theme().subtle))
                .child(tr("正在读取远端跟踪分支…", "Loading remote branches…"))
                .into_any_element(),
            Some(list) if !list.is_empty() => {
                let input_entity = form.input.clone();
                div()
                    .id("upstream-remote-list")
                    .max_h((viewport_height * 0.28).clamp(px(90.), px(200.)))
                    .overflow_y_scroll()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .bg(rgb(theme().panel))
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(list.iter().enumerate().map(|(idx, name)| {
                        let pick = name.clone();
                        let input = input_entity.clone();
                        div()
                            .id(("pick-upstream", idx))
                            .role(Role::Button)
                            .tab_index(0)
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(4.))
                            .hover(|s| s.bg(rgb(theme().active)))
                            .text_size(px(12.))
                            .child(name.clone())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                input.update(cx, |field, cx| field.set_text(pick.clone(), cx));
                                cx.notify();
                            }))
                    }))
                    .into_any_element()
            }
            _ => div()
                .text_size(px(11.5))
                .text_color(rgb(theme().subtle))
                .child(tr(
                    "尚未发现远端跟踪分支（可先执行 Fetch 或手动输入 remote/branch）",
                    "No remote branches found. Fetch first or type remote/branch.",
                ))
                .into_any_element(),
        };

        div()
            .key_context("GroupNameDialog")
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(
                cx.listener(|view, _: &Confirm, window, cx| view.confirm_set_upstream(window, cx)),
            )
            .child(dialog_heading(tr(
                "设置分支上游跟踪",
                "Set upstream branch",
            )))
            .child(review_detail(
                tr("本地分支", "Local branch"),
                form.branch_name.clone(),
            ))
            .child(review_detail(
                tr("当前上游", "Current upstream"),
                form.current_upstream
                    .clone()
                    .unwrap_or_else(|| tr("未设置", "Not set").into()),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(theme().muted))
                            .child(tr(
                                "目标上游分支（点击下方候选快速填入或手动输入）",
                                "Upstream branch (pick a suggestion below or type one)",
                            )),
                    )
                    .child(form.input.clone())
                    .child(branch_chips),
            )
            .children(
                form.error
                    .clone()
                    .map(|error| div().text_color(rgb(theme().error)).child(error)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when(has_upstream, |row| {
                        row.child(
                            danger_button(
                                "unset-upstream-btn",
                                tr("解除上游", "Unset upstream"),
                                enabled,
                            )
                            .when(enabled, |btn| {
                                btn.on_click(cx.listener(move |view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                    view.dispatch_repo_op(
                                        RepoOpAction::SetBranchUpstream {
                                            snapshot: unset_snap.clone(),
                                            reference: unset_ref.clone(),
                                            upstream: None,
                                        },
                                        cx,
                                    );
                                }))
                            }),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        text_button("cancel-set-upstream", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        command_button(
                            "confirm-set-upstream",
                            tr("保存上游", "Save upstream"),
                            true,
                            enabled,
                        )
                        .when(enabled, |btn| {
                            btn.on_click(cx.listener(|view, _, window, cx| {
                                view.confirm_set_upstream(window, cx);
                            }))
                        }),
                    ),
            )
    }

    pub(super) fn prepare_remote(
        &mut self,
        kind: RemoteOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_remote_for_branch(kind, None, window, cx);
    }

    pub(super) fn prepare_remote_for_branch(
        &mut self,
        kind: RemoteOperation,
        branch_ref: Option<OsString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.daily_can_write()
            && let Some(target) = self.active_worktree().cloned()
        {
            let dialog_kind = match kind {
                RemoteOperation::Pull => ReviewDialog::Pull {
                    strategy: self.default_pull_strategy,
                    branch_ref: branch_ref.clone(),
                },
                RemoteOperation::Push => ReviewDialog::Push {
                    force_with_lease: false,
                    up_to: None,
                    branch_ref: branch_ref.clone(),
                },
            };
            self.open_git_review(
                dialog_kind,
                target.clone(),
                DailyAction::PrepareRemote {
                    target,
                    kind,
                    branch_ref,
                },
                window,
                cx,
            );
        }
    }

    pub(super) fn switch_remote_review_branch(
        &mut self,
        branch_ref: Option<OsString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::Dialog(Dialog::GitReview { kind, target })) = self.overlay.as_ref()
        else {
            return;
        };
        let target = target.clone();
        if !self.daily_can_write() || self.active_worktree() != Some(&target) {
            return;
        }
        let (op, next_kind) = match kind {
            ReviewDialog::Pull { strategy, .. } => (
                RemoteOperation::Pull,
                ReviewDialog::Pull {
                    strategy: *strategy,
                    branch_ref: branch_ref.clone(),
                },
            ),
            ReviewDialog::Push {
                force_with_lease,
                up_to: None,
                ..
            } => (
                RemoteOperation::Push,
                ReviewDialog::Push {
                    force_with_lease: *force_with_lease,
                    up_to: None,
                    branch_ref: branch_ref.clone(),
                },
            ),
            _ => return,
        };
        self.open_git_review(
            next_kind,
            target.clone(),
            DailyAction::PrepareRemote {
                target,
                kind: op,
                branch_ref,
            },
            window,
            cx,
        );
    }

    fn checkout_and_pull_review_branch(
        &mut self,
        branch_ref: OsString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.daily_can_write() {
            return;
        }
        let Some(target) = self.active_worktree().cloned() else {
            return;
        };
        let Some(snapshot) = self
            .active_branch_snapshot()
            .filter(|s| s.worktree() == &target)
        else {
            return;
        };
        self.pending_pull_after_switch = Some((target, branch_ref.clone()));
        self.close_overlay(window, cx);
        self.dispatch_daily(
            DailyAction::SwitchBranch {
                snapshot,
                reference: branch_ref,
            },
            cx,
        );
    }

    pub(super) fn prepare_push_up_to(
        &mut self,
        oid: String,
        subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.daily_can_write()
            && let Some(target) = self.active_worktree().cloned()
        {
            self.open_git_review(
                ReviewDialog::Push {
                    force_with_lease: false,
                    up_to: Some((oid, subject)),
                    branch_ref: None,
                },
                target.clone(),
                DailyAction::PrepareRemote {
                    target,
                    kind: RemoteOperation::Push,
                    branch_ref: None,
                },
                window,
                cx,
            );
        }
    }

    pub(super) fn open_git_review(
        &mut self,
        kind: ReviewDialog,
        target: WorktreeTarget,
        action: DailyAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_details_expanded = false;
        self.open_confirmation(Dialog::GitReview { kind, target }, window, cx);
        self.dispatch_daily(action, cx);
    }

    fn confirm_git_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Dialog(Dialog::GitReview { kind, target })) = self.overlay.as_ref()
        else {
            return;
        };
        let kind = kind.clone();
        let target = target.clone();
        if !self.daily_can_write() || self.active_worktree() != Some(&target) {
            return;
        }
        let Some(review_ref) = self
            .workspace
            .daily
            .review
            .as_ref()
            .filter(|review| kind.matches(&target, review))
        else {
            return;
        };
        let review_id = review_ref.id;
        let preview_is_current = match &review_ref.kind {
            ReviewKind::Remote(preview) => preview.is_current_branch(),
            ReviewKind::Commit { .. } => true,
        };
        match kind {
            ReviewDialog::Commit { push_after } => {
                if push_after {
                    self.pending_push_commit = Some(target);
                } else {
                    self.pending_push_commit = None;
                }
                self.dispatch_daily(
                    DailyAction::ConfirmCommit {
                        id: review_id,
                        options: self.commit_options(),
                    },
                    cx,
                );
            }
            ReviewDialog::Pull { strategy, .. } => {
                let effective_strategy = if preview_is_current {
                    self.default_pull_strategy = strategy;
                    self.save_preferences();
                    strategy
                } else {
                    PullStrategy::FastForwardOnly
                };
                self.dispatch_daily(
                    DailyAction::ConfirmRemote {
                        id: review_id,
                        pull: effective_strategy,
                        push: PushOptions::default(),
                    },
                    cx,
                );
            }
            ReviewDialog::Push {
                force_with_lease,
                up_to,
                ..
            } => {
                self.dispatch_daily(
                    DailyAction::ConfirmRemote {
                        id: review_id,
                        pull: PullStrategy::FastForwardOnly,
                        push: PushOptions {
                            force_with_lease,
                            up_to_oid: up_to.map(|(oid, _)| oid),
                        },
                    },
                    cx,
                );
            }
        }
        self.dismiss_overlay_after_submit(window, cx);
    }

    pub(super) fn git_review_dialog(
        &self,
        kind: &ReviewDialog,
        target: &WorktreeTarget,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let daily = &self.workspace.daily;
        let current = self.active_worktree() == Some(target);
        let review = daily
            .review
            .as_ref()
            .filter(|review| current && kind.matches(target, review));
        let ready = review.is_some() && self.daily_can_write();
        let path = githalo::platform::display_path(&target.root)
            .display()
            .to_string();
        let content = match review {
            Some(review) => match &review.kind {
                ReviewKind::Commit {
                    preview,
                    message,
                    scope,
                } => {
                    let push_after = matches!(kind, ReviewDialog::Commit { push_after: true });
                    let files = preview
                        .files
                        .iter()
                        .map(path_label)
                        .collect::<Vec<_>>()
                        .join("\n");
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(review_detail(
                            tr("本地分支", "Local branch"),
                            branch_label(
                                preview.head.branch_ref.as_deref(),
                                preview.head.oid.as_deref(),
                            ),
                        ))
                        .child(review_detail(tr("提交范围", "Commit range"), scope.clone()))
                        .child(review_detail(
                            tr("提交说明", "Commit message"),
                            message.clone(),
                        ))
                        .child(review_detail(tr("变更文件", "Changed files"), files))
                        .child(
                            div()
                                .id("commit-push-after-toggle")
                                .role(Role::CheckBox)
                                .aria_label(tr(
                                    "提交完成后立即打开 Push 确认",
                                    "Open push review right after committing",
                                ))
                                .aria_toggled(if push_after {
                                    Toggled::True
                                } else {
                                    Toggled::False
                                })
                                .tab_index(0)
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .rounded(px(4.))
                                .px(px(6.))
                                .py(px(4.))
                                .hover(|s| s.bg(rgb(theme().hover)))
                                .child(check_indicator(push_after))
                                .child(tr(
                                    "提交完成后立即打开 Push 预览（Commit & Push）",
                                    "Open push preview after committing (Commit & Push)",
                                ))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(Overlay::Dialog(Dialog::GitReview {
                                        kind: ReviewDialog::Commit { push_after },
                                        ..
                                    })) = &mut view.overlay
                                    {
                                        *push_after = !*push_after;
                                        cx.notify();
                                    }
                                })),
                        )
                        .children(
                            self.daily_ui
                                .review_patch
                                .as_ref()
                                .filter(|(id, _)| *id == review.id)
                                .map(|(_, patch)| {
                                    let patch = patch.clone();
                                    let count = patch.lines.len();
                                    let longest = patch.longest;
                                    uniform_list(
                                        "commit-preview-lines",
                                        count,
                                        move |range, _, _| {
                                            let syntax_guard = patch.borrow_syntax();
                                            range
                                                .filter_map(|index| {
                                                    let line = patch.lines.get(index)?;
                                                    let spans = syntax_guard
                                                        .as_ref()
                                                        .map_or(&[][..], |s| s.unified_at(index));
                                                    Some(line.row(spans))
                                                })
                                                .collect::<Vec<_>>()
                                        },
                                    )
                                    .with_width_from_item(longest)
                                    .with_horizontal_sizing_behavior(
                                        ListHorizontalSizingBehavior::Unconstrained,
                                    )
                                    .h((viewport_height * 0.35).clamp(px(100.), px(270.)))
                                    .bg(rgb(theme().panel))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(rgb(theme().border))
                                }),
                        )
                }
                ReviewKind::Remote(preview) => self.remote_review(preview, kind, cx),
            },
            None => {
                let (message, color) = if !current {
                    (
                        tr(
                            "选中的仓库已变更，请重新选择操作",
                            "The selected repository changed. Choose the action again.",
                        ),
                        theme().error,
                    )
                } else if daily.preparing {
                    (tr("正在读取操作预览…", "Loading preview…"), theme().subtle)
                } else if let Some(error) = &daily.error {
                    (error.as_str(), theme().error)
                } else {
                    (
                        tr(
                            "预览已更新，请重新选择操作",
                            "The preview was updated. Choose the action again.",
                        ),
                        theme().subtle,
                    )
                };
                div().text_color(rgb(color)).child(message.to_owned())
            }
        };
        let is_force_push = matches!(
            kind,
            ReviewDialog::Push {
                force_with_lease: true,
                ..
            }
        );
        let diverged_switch_ref = review.and_then(|r| match &r.kind {
            ReviewKind::Remote(p)
                if p.kind() == RemoteOperation::Pull
                    && !p.is_current_branch()
                    && p.is_known_diverged() =>
            {
                let target_ref = p.branch_ref();
                let can_switch = self
                    .active_branch_snapshot()
                    .filter(|snap| snap.worktree() == target)
                    .is_some_and(|snap| {
                        snap.branches().iter().any(|b| {
                            b.reference.as_os_str() == target_ref
                                && b.worktree_path
                                    .as_ref()
                                    .is_none_or(|wp| wp == &snap.worktree().root)
                        })
                    });
                can_switch.then(|| target_ref.to_os_string())
            }
            _ => None,
        });
        let confirm_button = if is_force_push {
            danger_button("confirm-git-review", kind.confirm_label(), ready).when(ready, |button| {
                button.on_click(
                    cx.listener(|view, _, window, cx| view.confirm_git_review(window, cx)),
                )
            })
        } else if diverged_switch_ref.is_some() {
            text_button(
                "confirm-git-review",
                tr("仍尝试快进", "Try Fast-Forward"),
                ready,
            )
            .when(ready, |button| {
                button.on_click(
                    cx.listener(|view, _, window, cx| view.confirm_git_review(window, cx)),
                )
            })
        } else {
            command_button("confirm-git-review", kind.confirm_label(), true, ready).when(
                ready,
                |button| {
                    button.on_click(
                        cx.listener(|view, _, window, cx| view.confirm_git_review(window, cx)),
                    )
                },
            )
        };
        let checkout_and_pull_btn = diverged_switch_ref.map(|switch_ref| {
            command_button(
                "checkout-and-pull-review",
                tr("检出并拉取", "Checkout & Pull"),
                true,
                ready,
            )
            .when(ready, |button| {
                button.on_click(cx.listener(move |view, _, window, cx| {
                    view.checkout_and_pull_review_branch(switch_ref.clone(), window, cx);
                }))
            })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h_0()
            .child(dialog_heading(kind.title()))
            .child(
                div()
                    .id("review-content")
                    .min_h_0()
                    .max_h(viewport_height - px(146.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(review_detail(tr("仓库", "Repository"), path))
                    .child(content),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_end()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text_button("cancel-git-dialog", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(confirm_button)
                    .children(checkout_and_pull_btn),
            )
    }

    fn remote_review(
        &self,
        preview: &RemotePreview,
        dialog_kind: &ReviewDialog,
        cx: &mut Context<Self>,
    ) -> Div {
        let pull = preview.kind() == RemoteOperation::Pull;
        let is_current = preview.is_current_branch();
        let remote = if preview.remote() == "." {
            tr("当前仓库（.）", "Local repository (.)").into()
        } else {
            preview.remote().to_string_lossy().into_owned()
        };
        let local_name = preview.branch_ref().to_string_lossy();
        let local_name = local_name
            .strip_prefix("refs/heads/")
            .unwrap_or(&local_name)
            .to_owned();
        let remote_short = preview.remote_ref().to_string_lossy();
        let remote_name = format!(
            "{remote}/{}",
            remote_short
                .strip_prefix("refs/heads/")
                .unwrap_or(&remote_short)
        );
        let upstream = if is_current {
            self.workspace
                .repo(preview.worktree().id)
                .and_then(|repo| repo.upstream.as_deref())
                .unwrap_or(tr("未设置上游", "No upstream"))
                .to_owned()
        } else {
            remote_name.clone()
        };
        let technical = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(review_detail(
                tr("本地分支", "Branch"),
                preview.branch_ref().to_string_lossy().into_owned(),
            ))
            .child(review_detail(
                tr("分支提交", "Tip"),
                preview.head_oid().to_owned(),
            ))
            .when(!pull, |body| {
                body.child(review_detail(tr("比较上游", "Upstream"), upstream.clone()))
            })
            .child(review_detail(
                if pull {
                    tr("来源远端", "From Remote")
                } else {
                    tr("推送远端", "Push Remote")
                },
                remote.clone(),
            ))
            .child(review_detail(
                if pull {
                    tr("来源引用", "Source Ref")
                } else {
                    tr("目标引用", "Target Ref")
                },
                preview.remote_ref().to_string_lossy().into_owned(),
            ))
            .children(preview.remote_url().map(|url| {
                review_detail(
                    tr("远端地址", "Remote URL"),
                    url.to_string_lossy().into_owned(),
                )
            }));

        let endpoint = |label: &'static str, name: &str| {
            div()
                .min_w_0()
                .flex_1()
                .rounded(px(6.))
                .p(px(10.))
                .bg(rgb(theme().sidebar_bg))
                .border_1()
                .border_color(rgb(theme().border))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme().muted))
                        .child(label),
                )
                .child(
                    elide(name.to_owned())
                        .text_ellipsis_middle()
                        .font_weight(FontWeight::SEMIBOLD),
                )
        };
        let local_label = if is_current {
            tr("本地分支（当前）", "Local branch (Current)")
        } else {
            tr("本地分支（非当前）", "Local branch (Non-current)")
        };
        let local = endpoint(local_label, &local_name);
        let dest = endpoint(tr("远端分支", "Remote branch"), &remote_name);
        let (from, to) = if pull { (dest, local) } else { (local, dest) };
        let quick_switcher = (!matches!(dialog_kind, ReviewDialog::Push { up_to: Some(_), .. }))
            .then(|| self.remote_branch_quick_switcher(preview, cx))
            .flatten();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .children(quick_switcher)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(from)
                    .child("→")
                    .child(to),
            );
        if matches!(dialog_kind, ReviewDialog::Push { up_to: None, .. }) {
            if let Some(rows) = preview.outgoing() {
                let summary = match (is_zh(), rows.len()) {
                    (true, 0) => "与本地跟踪引用相比，没有新增提交".to_owned(),
                    (false, 0) => "No new commits compared with the local tracking ref".to_owned(),
                    (true, 7) => "待推送提交 · 显示前 6 条（相对本地跟踪引用）".to_owned(),
                    (false, 7) => "First 6 outgoing commits · local tracking ref".to_owned(),
                    (true, n) => format!("{n} 个待推送提交 · 相对本地跟踪引用"),
                    (false, n) => format!("{n} outgoing · compared with local tracking ref"),
                };
                body = body
                    .child(div().font_weight(FontWeight::MEDIUM).child(summary))
                    .children(rows.iter().take(6).map(|(oid, title)| {
                        div()
                            .flex()
                            .gap(px(9.))
                            .items_center()
                            .child(
                                div()
                                    .font_family(super::history::mono_font())
                                    .text_color(rgb(theme().link))
                                    .child(oid.get(..8).unwrap_or(oid).to_owned()),
                            )
                            .child(elide(title.clone()))
                    }));
            } else {
                body = body.child(div().text_color(rgb(theme().muted)).child(tr(
                    "本地暂无目标分支的跟踪记录。",
                    "The destination has no local tracking reference.",
                )));
            }
        }
        body = body
            .child(
                div()
                    .id("sync-technical")
                    .role(Role::Button)
                    .aria_expanded(self.remote_details_expanded)
                    .aria_label(tr("技术详情", "Technical details"))
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .py(px(4.))
                    .child(icon(
                        if self.remote_details_expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        },
                        theme().muted,
                    ))
                    .child(tr("技术详情", "Technical details"))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.remote_details_expanded = !v.remote_details_expanded;
                        cx.notify();
                    })),
            )
            .when(self.remote_details_expanded, |d| d.child(technical));
        match dialog_kind {
            ReviewDialog::Pull { strategy, .. } => {
                if !is_current {
                    let banner = if preview.is_known_diverged() {
                        div()
                            .mt(px(2.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme().warn_border))
                            .bg(rgb(theme().warn_bg))
                            .text_size(px(11.5))
                            .text_color(rgb(theme().warning))
                            .child(if is_zh() {
                                format!(
                                    "本地分支 {local_name} 与上游已分叉，无法在不检出时快进更新；点击下方「检出并拉取」将先切换到 {local_name} 再选择合并或变基。"
                                )
                            } else {
                                format!(
                                    "Local branch {local_name} has diverged from upstream and cannot fast-forward without checkout. Click \"Checkout & Pull\" below to switch to {local_name} and choose Merge or Rebase."
                                )
                            })
                    } else {
                        div()
                            .mt(px(2.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .bg(rgb(theme().sidebar_bg))
                            .text_size(px(11.5))
                            .text_color(rgb(theme().muted))
                            .child(if is_zh() {
                                format!(
                                    "无工作区快进（--ff-only）：直接快进更新本地分支 {local_name}，当前检出分支与工作区文件保持不变。"
                                )
                            } else {
                                format!(
                                    "Worktree-free fast-forward (--ff-only): updates {local_name} directly while keeping the current HEAD and working tree untouched."
                                )
                            })
                    };
                    body = body.child(banner);
                } else {
                    let current = *strategy;
                    let strategies = [
                        PullStrategy::FastForwardOnly,
                        PullStrategy::Merge,
                        PullStrategy::Rebase,
                    ];
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .mt(px(4.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme().muted))
                                    .child(tr("更新策略（Pull Strategy）", "Pull Strategy")),
                            )
                            .child(div().flex().gap(px(6.)).children(
                                strategies.into_iter().enumerate().map(|(idx, item)| {
                                    let selected = current == item;
                                    div()
                                        .id(("pull-strategy", idx))
                                        .role(Role::Button)
                                        .aria_selected(selected)
                                        .tab_index(0)
                                        .flex_1()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(px(5.))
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
                                        .text_color(rgb(if selected {
                                            theme().link
                                        } else {
                                            theme().text
                                        }))
                                        .text_size(px(12.))
                                        .font_weight(if selected {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .hover(|s| {
                                            s.bg(rgb(if selected {
                                                theme().accent_bg
                                            } else {
                                                theme().hover
                                            }))
                                        })
                                        .child(item.label())
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            if let Some(Overlay::Dialog(Dialog::GitReview {
                                                kind: ReviewDialog::Pull { strategy, .. },
                                                ..
                                            })) = &mut view.overlay
                                            {
                                                *strategy = item;
                                                cx.notify();
                                            }
                                        }))
                                }),
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(theme().subtle))
                                    .child(current.description()),
                            ),
                    );
                }
            }
            ReviewDialog::Push {
                force_with_lease,
                up_to,
                ..
            } => {
                if !is_current {
                    body = body.child(
                        div()
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .bg(rgb(theme().sidebar_bg))
                            .text_size(px(11.5))
                            .text_color(rgb(theme().muted))
                            .child(if is_zh() {
                                format!(
                                    "直接推送非当前本地分支 {local_name}，不会切换当前工作区。"
                                )
                            } else {
                                format!(
                                    "Pushing non-current branch {local_name} directly without switching the working tree."
                                )
                            }),
                    );
                }
                let force = *force_with_lease;
                if let Some((oid, subject)) = up_to {
                    body = body.child(
                        div()
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgb(theme().accent_border))
                            .bg(rgb(theme().accent_bg))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(pill(
                                if is_zh() {
                                    format!("上界 {}", oid.get(..8).unwrap_or(oid))
                                } else {
                                    format!("Up to {}", oid.get(..8).unwrap_or(oid))
                                },
                                theme().card,
                                theme().accent_border,
                                theme().link,
                            ))
                            .child(
                                elide(if is_zh() {
                                    format!("仅推送至提交：{subject}")
                                } else {
                                    format!("Push only up to commit: {subject}")
                                })
                                .flex_1()
                                .text_size(px(12.))
                                .text_color(rgb(theme().text)),
                            ),
                    );
                }
                body = body
                    .child(
                        div()
                            .id("push-force-with-lease")
                            .role(Role::CheckBox)
                            .aria_label(tr(
                                "安全强制推送（--force-with-lease）",
                                "Safe force push (--force-with-lease)",
                            ))
                            .aria_toggled(if force { Toggled::True } else { Toggled::False })
                            .tab_index(0)
                            .mt(px(4.))
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .rounded(px(4.))
                            .px(px(6.))
                            .py(px(4.))
                            .hover(|s| s.bg(rgb(theme().hover)))
                            .child(check_indicator(force))
                            .child(tr(
                                "安全强制推送（--force-with-lease）",
                                "Force push with lease (--force-with-lease)",
                            ))
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(Overlay::Dialog(Dialog::GitReview {
                                    kind: ReviewDialog::Push { force_with_lease, .. },
                                    ..
                                })) = &mut view.overlay
                                {
                                    *force_with_lease = !*force_with_lease;
                                    cx.notify();
                                }
                            })),
                    )
                    .when(force, |body| {
                        body.child(
                            div()
                                .px(px(10.))
                                .py(px(7.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(rgb(theme().danger_border))
                                .bg(rgb(theme().danger_bg))
                                .text_size(px(11.5))
                                .text_color(rgb(theme().error))
                                .child(tr(
                                    "风险提示：将使用 --force-with-lease 覆盖远端分支历史（适用于 Amend 或 Rebase 后）。若远端存在未拉取的新提交，Git 会自动拒绝推送以防覆盖他人改动。",
                                    "Warning: --force-with-lease rewrites remote history (useful after Amend/Rebase). Git will still reject the push if the remote has new unfetched commits.",
                                )),
                        )
                    });
            }
            ReviewDialog::Commit { .. } => {}
        }
        body
    }

    fn remote_branch_quick_switcher(
        &self,
        preview: &RemotePreview,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let snapshot = self
            .active_branch_snapshot()
            .filter(|snap| snap.worktree() == preview.worktree())?;
        let is_pull = preview.kind() == RemoteOperation::Pull;
        let current_head = snapshot.branch_ref();
        let active_preview_ref = preview.branch_ref();
        let selected_tree_ref = self
            .branches_ui
            .selected_key
            .as_deref()
            .and_then(|k| k.strip_prefix("ref:"));
        let filtered_ref = self.workspace.branch_filter.as_deref();
        let root = &snapshot.worktree().root;

        let mut candidates: Vec<&LocalBranch> = snapshot
            .branches()
            .iter()
            .filter(|branch| {
                let is_active_preview = branch.reference.as_os_str() == active_preview_ref;
                if is_active_preview {
                    return true;
                }
                if is_pull {
                    let is_head = current_head == Some(branch.reference.as_os_str());
                    let occupied_elsewhere = branch
                        .worktree_path
                        .as_ref()
                        .is_some_and(|path| path != root);
                    branch.upstream.is_some()
                        && !branch.upstream_gone
                        && (is_head || !occupied_elsewhere)
                } else {
                    true
                }
            })
            .collect();
        if candidates.len() < 2 {
            return None;
        }
        candidates.sort_by_key(|branch| {
            let r = branch.reference.as_os_str();
            let is_head = current_head == Some(r);
            let is_preview = r == active_preview_ref;
            let ref_lossy = branch.reference.to_string_lossy();
            let is_context = selected_tree_ref == Some(ref_lossy.as_ref())
                || filtered_ref == Some(ref_lossy.as_ref());
            let metric = if is_pull { branch.behind } else { branch.ahead };
            (
                !is_head,
                !is_preview,
                !is_context,
                std::cmp::Reverse(metric),
                branch.name.clone(),
            )
        });
        candidates.truncate(4);
        if candidates.len() < 2 {
            return None;
        }

        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme().muted))
                        .child(tr("目标分支", "Target Branch")),
                )
                .children(candidates.into_iter().enumerate().map(|(idx, branch)| {
                    let is_head = current_head == Some(branch.reference.as_os_str());
                    let is_selected = branch.reference.as_os_str() == active_preview_ref;
                    let short = branch.name.to_string_lossy().into_owned();
                    let count = if is_pull { branch.behind } else { branch.ahead };
                    let suffix = match (is_head, count > 0, is_pull) {
                        (true, true, true) => format!(" ({} · ↓{count})", tr("当前", "Current")),
                        (true, true, false) => format!(" ({} · ↑{count})", tr("当前", "Current")),
                        (true, false, _) => format!(" ({})", tr("当前", "Current")),
                        (false, true, true) => format!(" ↓{count}"),
                        (false, true, false) => format!(" ↑{count}"),
                        (false, false, _) => String::new(),
                    };
                    let next_ref = (!is_head).then(|| branch.reference.clone());
                    div()
                        .id(("remote-branch-pill", idx))
                        .role(Role::Button)
                        .aria_selected(is_selected)
                        .tab_index(0)
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(rgb(if is_selected {
                            theme().accent_border
                        } else {
                            theme().border
                        }))
                        .bg(rgb(if is_selected {
                            theme().accent_bg
                        } else {
                            theme().sidebar_bg
                        }))
                        .text_size(px(11.5))
                        .font_weight(if is_selected {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(rgb(if is_selected {
                            theme().link
                        } else {
                            theme().text
                        }))
                        .when(!is_selected, |el| {
                            el.cursor_pointer()
                                .hover(|s| s.bg(rgb(theme().hover)))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.switch_remote_review_branch(next_ref.clone(), window, cx);
                                }))
                        })
                        .child(format!("{short}{suffix}"))
                })),
        )
    }

    pub(super) fn review_buttons(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        confirm: fn(&mut DesktopView, &mut Window, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_shrink_0()
            .justify_end()
            .items_center()
            .gap(px(8.))
            .child(
                text_button("cancel-git-dialog", tr("取消", "Cancel"), false)
                    .on_click(cx.listener(|view, _, window, cx| view.close_overlay(window, cx))),
            )
            .child(
                command_button(id, label, true, enabled).when(enabled, |button| {
                    button
                        .on_click(cx.listener(move |view, _, window, cx| confirm(view, window, cx)))
                }),
            )
    }
}

fn menu_label(label: impl Into<SharedString>, subtitle: Option<String>) -> AnyElement {
    let label = label.into();
    super::overlay::record_menu_height(if subtitle.is_some() { 42.0 } else { 27.0 });
    div()
        .flex()
        .flex_col()
        .min_h(px(27.))
        .justify_center()
        .px(px(8.))
        .py(px(3.))
        .text_color(rgb(theme().muted))
        .child(elide(label))
        .children(subtitle.map(|subtitle| {
            div()
                .text_size(px(11.))
                .text_color(rgb(theme().subtle))
                .child(subtitle)
        }))
        .into_any_element()
}

/// Width of the label column in review/detail rows; English labels need more room than Chinese.
pub(super) fn detail_label_width() -> Pixels {
    if is_zh() { px(64.) } else { px(136.) }
}

pub(super) fn review_detail(
    label: &'static str,
    value: impl Into<SharedString>,
) -> impl IntoElement {
    let value = value.into();
    div()
        .id(label)
        .role(Role::Label)
        .aria_label(format!("{label} {value}"))
        .flex()
        .items_start()
        .gap(px(8.))
        .min_w_0()
        .child(
            div()
                .w(detail_label_width())
                .flex_shrink_0()
                .text_color(rgb(theme().muted))
                .font_weight(FontWeight::MEDIUM)
                .child(label),
        )
        .child(div().min_w_0().flex_1().child(value))
}

pub(super) fn branch_label(reference: Option<&OsStr>, oid: Option<&str>) -> String {
    reference
        .map(|reference| reference.to_string_lossy().into_owned())
        .unwrap_or_else(|| {
            oid.map_or_else(
                || tr("分离 HEAD", "Detached HEAD").into(),
                |oid| {
                    if is_zh() {
                        format!("分离 HEAD （{}）", oid.get(..8).unwrap_or(oid))
                    } else {
                        format!("Detached HEAD ({})", oid.get(..8).unwrap_or(oid))
                    }
                },
            )
        })
}
