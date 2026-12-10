//! Repository and application commands available from More Actions.

use super::{PickerKind, PickerRow};
use crate::ui::components::Icon;
use crate::ui::file_viewer::{ProjectEntryFormKind, reveal_in_file_manager};
use crate::ui::overlay::{Dialog, PathOperation};
use crate::ui::{DesktopView, StashSubTab};
use githalo::branch_ops::RemoteOperation;
use githalo::code_style::DEFAULT_CODE_FONT_SIZE;
use githalo::i18n::{CommitDetailsPosition, MarkdownViewMode, tr};
use githalo::theme::{self as app_theme, AccentColor, ThemePreference};
use githalo::workspace::{Action, DailyAction, Panel, WorktreeId};
use gpui::{Context, Window};
use std::path::PathBuf;

#[derive(Clone, Copy)]
pub(super) enum ToolbarAction {
    SwitchRepo(WorktreeId),
    ChooseRepository,
    ShowPanel(Panel),
    Fetch,
    Pull,
    Push,
    NewBranch,
    CreateTag,
    ManageTags,
    ManageRemotes,
    ManageWorktrees,
    StashSave,
    ShelveChanges,
    ScanNested,
    AddLocalRepo,
    CloneRepo,
    InitRepo,
    NewGroup,
    NewFile,
    RevealInFinder,
    ReloadAll,
    ToggleBranchesColumn,
    ToggleBranchesDrawer,
    ToggleCommitDetails,
    ToggleCommitDetailsPosition,
    ToggleDiffMode,
    ToggleDiffIgnoreWhitespace,
    ToggleDiffShowWhitespace,
    CodeFontIncrease,
    CodeFontDecrease,
    CodeFontReset,
    OpenCodeDiffSettings,
    SetMarkdownViewMode(MarkdownViewMode),
    ToggleMarkdownToc,
    ToggleTheme,
    SetTheme(ThemePreference),
    CustomizeAccentColor,
    ResetAccentColor,
    OpenSettings,
    OpenShortcuts,
    CheckForUpdates,
    OpenAbout,
}

impl DesktopView {
    pub(super) fn run_toolbar_action(
        &mut self,
        cmd: ToolbarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlay(window, cx);
        match cmd {
            ToolbarAction::SwitchRepo(id) => {
                if self.workspace.repo(id).is_some() {
                    self.select_repo(id, None, window, cx);
                }
            }
            ToolbarAction::ChooseRepository => {
                self.open_toolbar_picker(PickerKind::Repositories, window, cx)
            }
            ToolbarAction::ShowPanel(panel) => {
                self.sidebar_visible = true;
                self.dispatch(Action::ShowPanel(panel), cx);
                self.refresh_app_menus(cx);
            }
            ToolbarAction::Fetch => {
                if let Some(id) = self.workspace.selected {
                    self.dispatch(Action::FetchRepo(id), cx);
                }
            }
            ToolbarAction::Pull => self.prepare_remote(RemoteOperation::Pull, window, cx),
            ToolbarAction::Push => self.prepare_remote(RemoteOperation::Push, window, cx),
            ToolbarAction::NewBranch => {
                if let Some(snapshot) = self.active_branch_snapshot() {
                    self.open_branch_form(snapshot, window, cx);
                } else if self.active_worktree().is_some() {
                    self.pending_open_new_branch = true;
                    self.dispatch_daily(DailyAction::LoadBranches, cx);
                }
            }
            ToolbarAction::CreateTag => {
                if let Some(oid) = self
                    .workspace
                    .selected_commit
                    .clone()
                    .or_else(|| self.workspace.commits.first().map(|c| c.oid.clone()))
                {
                    self.open_create_tag_dialog(oid, window, cx);
                }
            }
            ToolbarAction::ManageTags => {
                if let Some(target) = self.active_worktree().cloned() {
                    self.open_tags_dialog(target, None, window, cx);
                }
            }
            ToolbarAction::ManageRemotes => {
                if let Some(target) = self.active_worktree().cloned() {
                    self.open_remotes_dialog(target, window, cx);
                }
            }
            ToolbarAction::ManageWorktrees => {
                if self.active_worktree().is_some() {
                    self.sidebar_visible = true;
                    self.dispatch(Action::ShowPanel(Panel::Worktrees), cx);
                    self.refresh_app_menus(cx);
                }
            }
            ToolbarAction::StashSave => {
                self.open_stash_panel(Some(StashSubTab::Stash), cx);
                self.pending_open_stash_save = self.active_worktree().is_some();
            }
            ToolbarAction::ShelveChanges => {
                self.open_stash_panel(Some(StashSubTab::Shelf), cx);
                self.open_shelve_dialog(Vec::new(), window, cx);
            }
            ToolbarAction::ScanNested => {
                if let Some(id) = self.workspace.selected {
                    self.dispatch(Action::ScanNested(id), cx);
                }
            }
            ToolbarAction::AddLocalRepo => {
                self.select_path(PathOperation::Add(None), window, cx);
            }
            ToolbarAction::CloneRepo => self.open_clone_dialog(None, window, cx),
            ToolbarAction::InitRepo => self.open_init_dialog(None, window, cx),
            ToolbarAction::NewGroup => self.open_group_name(None, window, cx),
            ToolbarAction::NewFile => {
                if self.active_worktree().is_some() {
                    self.open_project_entry_form(
                        ProjectEntryFormKind::NewFile,
                        PathBuf::new(),
                        None,
                        window,
                        cx,
                    );
                }
            }
            ToolbarAction::RevealInFinder => {
                if let Some(target) = self.active_worktree()
                    && let Err(err) = reveal_in_file_manager(&target.root, cx)
                {
                    self.notice = Some(err);
                    cx.notify();
                }
            }
            ToolbarAction::ReloadAll => {
                self.dispatch(Action::Reload, cx);
            }
            ToolbarAction::ToggleBranchesColumn => {
                self.toggle_branches_panel(cx);
                self.refresh_app_menus(cx);
            }
            ToolbarAction::ToggleBranchesDrawer => {
                self.show_branches_drawer = !self.show_branches_drawer;
                self.ensure_branches_loaded_if_visible(cx);
                self.save_preferences();
                cx.notify();
            }
            ToolbarAction::ToggleCommitDetails => {
                self.show_commit_details = !self.show_commit_details;
                self.save_preferences();
                self.refresh_app_menus(cx);
                cx.notify();
            }
            ToolbarAction::ToggleCommitDetailsPosition => {
                let next = match self.commit_details_position {
                    CommitDetailsPosition::Right => CommitDetailsPosition::Bottom,
                    CommitDetailsPosition::Bottom => CommitDetailsPosition::Right,
                };
                if !self.show_commit_details {
                    self.show_commit_details = true;
                }
                self.set_commit_details_position(next, cx);
            }
            ToolbarAction::ToggleDiffMode => {
                self.set_diff_side_by_side(!self.diff_side_by_side, cx);
            }
            ToolbarAction::ToggleDiffIgnoreWhitespace => {
                self.set_diff_ignore_whitespace(!self.diff_ignore_whitespace, cx);
            }
            ToolbarAction::ToggleDiffShowWhitespace => {
                self.set_diff_show_whitespace(!self.diff_show_whitespace, cx);
            }
            ToolbarAction::CodeFontIncrease => {
                self.step_code_font_size(1, cx);
            }
            ToolbarAction::CodeFontDecrease => {
                self.step_code_font_size(-1, cx);
            }
            ToolbarAction::CodeFontReset => {
                self.set_code_font_size(DEFAULT_CODE_FONT_SIZE, cx);
            }
            ToolbarAction::OpenCodeDiffSettings => {
                self.open_code_diff_settings_dialog(window, cx);
            }
            ToolbarAction::SetMarkdownViewMode(mode) => {
                self.set_markdown_view_mode(mode, window, cx);
            }
            ToolbarAction::ToggleMarkdownToc => {
                self.toggle_markdown_toc(cx);
            }
            ToolbarAction::ToggleTheme => self.toggle_theme(window, cx),
            ToolbarAction::SetTheme(pref) => self.set_theme(pref, window, cx),
            ToolbarAction::CustomizeAccentColor => self.open_accent_color_settings(window, cx),
            ToolbarAction::ResetAccentColor => {
                self.set_accent_color(AccentColor::Default, true, true, window, cx);
            }
            ToolbarAction::OpenSettings => self.open_settings_dialog(window, cx),
            ToolbarAction::OpenShortcuts => self.open_confirmation(Dialog::Shortcuts, window, cx),
            ToolbarAction::CheckForUpdates => self.open_update_dialog(window, cx),
            ToolbarAction::OpenAbout => self.open_confirmation(Dialog::About, window, cx),
        }
    }
}
fn key_label(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

pub(super) fn action_rows(
    query: &str,
    has_repo: bool,
    update_label: Option<String>,
) -> Vec<PickerRow> {
    use ToolbarAction::*;
    let normalized = query.to_lowercase();
    let tokens: Vec<_> = normalized.split_whitespace().collect();
    let searching = !tokens.is_empty();
    let show_update = update_label.is_some();
    let mut rows = Vec::new();
    let mut add = |command, icon, zh: &'static str, en: &'static str, shortcut| {
        let mut label = tr(zh, en).to_owned();
        if matches!(command, CheckForUpdates)
            && let Some(status) = &update_label
        {
            label = status.clone();
        }
        if searching {
            let names = format!("{zh} {en} {label}").to_lowercase();
            if !tokens.iter().all(|word| names.contains(word)) {
                return;
            }
        }
        rows.push(PickerRow::Action {
            command,
            label,
            icon,
            shortcut,
        });
    };
    if has_repo {
        add(NewBranch, Icon::Branch, "新建分支…", "New Branch…", "");
        add(
            ManageRemotes,
            Icon::Globe,
            "管理远端…",
            "Manage Remotes…",
            "",
        );
        add(ManageTags, Icon::Tag, "管理标签…", "Manage Tags…", "");
        add(
            ManageWorktrees,
            Icon::Branch,
            "打开 Worktree 面板",
            "Open Worktree Panel",
            key_label("⌘4", "Ctrl+4"),
        );
    }
    if !has_repo || searching {
        add(
            AddLocalRepo,
            Icon::Add,
            "添加本地仓库…",
            "Add Local Repository…",
            key_label("⌘O", "Ctrl+O"),
        );
        add(
            CloneRepo,
            Icon::Download,
            "克隆仓库…",
            "Clone Repository…",
            "",
        );
        add(
            InitRepo,
            Icon::RepoBook,
            "初始化仓库…",
            "Init Repository…",
            "",
        );
    }
    add(
        OpenSettings,
        Icon::Settings,
        "偏好设置…",
        "Preferences & Settings…",
        key_label("⌘,", "Ctrl+,"),
    );
    if show_update || searching {
        add(
            CheckForUpdates,
            Icon::Refresh,
            "检查软件更新…",
            "Check for Updates…",
            "",
        );
    }
    if !searching {
        return rows;
    }

    if has_repo {
        add(
            ChooseRepository,
            Icon::Repositories,
            "切换仓库…",
            "Switch Repository…",
            "",
        );
        add(
            Fetch,
            Icon::Refresh,
            "获取远端更新",
            "Fetch Remote Updates",
            key_label("⇧⌘T", "Ctrl+Shift+T"),
        );
        add(
            Pull,
            Icon::Download,
            "拉取当前分支…",
            "Pull Current Branch…",
            key_label("⌘T", "Ctrl+T"),
        );
        add(
            Push,
            Icon::Upload,
            "推送当前分支…",
            "Push Current Branch…",
            key_label("⇧⌘K", "Ctrl+Shift+K"),
        );
        add(
            ShowPanel(Panel::Commit),
            Icon::File,
            "打开 Commit 提交面板",
            "Open Commit Panel",
            key_label("⌘K", "Ctrl+K"),
        );
        add(CreateTag, Icon::Tag, "新建标签…", "Create Tag…", "");
        add(
            StashSave,
            Icon::Shelve,
            "保存 Stash…",
            "Stash Working Changes…",
            "",
        );
        add(
            ShelveChanges,
            Icon::Shelve,
            "搁置改动到 Shelf…",
            "Shelve Changes to Shelf…",
            "",
        );
        add(
            ScanNested,
            Icon::Stack,
            "扫描嵌套子仓库…",
            "Scan Nested Repositories…",
            "",
        );
        add(
            NewFile,
            Icon::File,
            "新建项目文件…",
            "New Project File…",
            "",
        );
        if cfg!(target_os = "macos") {
            add(
                RevealInFinder,
                Icon::Folder,
                "在 Finder 中显示当前仓库",
                "Reveal Repository in Finder",
                "",
            );
        } else {
            add(
                RevealInFinder,
                Icon::Folder,
                "在文件管理器中显示当前仓库",
                "Reveal Repository in File Manager",
                "",
            );
        }
    }
    add(
        NewGroup,
        Icon::Add,
        "新建仓库分组…",
        "New Repository Group…",
        "",
    );
    add(
        ShowPanel(Panel::Repositories),
        Icon::Repositories,
        "显示仓库面板",
        "Show Repositories Panel",
        key_label("⌘1", "Ctrl+1"),
    );
    add(
        ShowPanel(Panel::ProjectFiles),
        Icon::Folder,
        "显示项目文件面板",
        "Show Project Files Panel",
        key_label("⌘2", "Ctrl+2"),
    );
    add(
        ShowPanel(Panel::Worktrees),
        Icon::Branch,
        "显示 Worktree 面板",
        "Show Worktree Panel",
        key_label("⌘4", "Ctrl+4"),
    );
    add(
        ShowPanel(Panel::Stash),
        Icon::Shelve,
        "显示 Stash / Shelf 面板",
        "Show Stash / Shelf Panel",
        key_label("⌘5", "Ctrl+5"),
    );
    add(
        ToggleBranchesColumn,
        Icon::PanelLeft,
        "显示 / 隐藏独立分支分栏",
        "Toggle Standalone Branches Column",
        key_label("⌘B", "Ctrl+B"),
    );
    add(
        ToggleBranchesDrawer,
        Icon::Branch,
        "显示 / 隐藏侧栏底部分支抽屉",
        "Toggle Sidebar Branches Drawer",
        "",
    );
    add(
        ToggleCommitDetails,
        Icon::PanelRight,
        "显示 / 隐藏提交详情面板",
        "Toggle Commit Details Pane",
        "",
    );
    add(
        ToggleCommitDetailsPosition,
        Icon::PanelBottom,
        "切换提交详情位置（右侧 / 底部）",
        "Toggle Commit Details Position (Right / Bottom)",
        "",
    );
    add(
        ToggleDiffMode,
        Icon::Compare,
        "切换并排 / 统一 Diff 视图",
        "Toggle Split / Unified Diff",
        "",
    );
    add(
        ToggleDiffIgnoreWhitespace,
        Icon::Compare,
        "切换 Diff 忽略空白字符变更",
        "Toggle Ignore Whitespace Changes in Diff",
        "",
    );
    add(
        ToggleDiffShowWhitespace,
        Icon::Eye,
        "切换显示空白字符（空格 / Tab / 行尾空白）",
        "Toggle Show Whitespace Characters",
        "",
    );
    add(
        CodeFontIncrease,
        Icon::Add,
        "增大代码字号",
        "Increase Code Font Size",
        key_label("⌥⌘=", "Ctrl+Alt+="),
    );
    add(
        CodeFontDecrease,
        Icon::Minus,
        "减小代码字号",
        "Decrease Code Font Size",
        key_label("⌥⌘-", "Ctrl+Alt+-"),
    );
    add(
        CodeFontReset,
        Icon::Refresh,
        "重置代码字号为默认 (13px)",
        "Reset Code Font Size (13px)",
        key_label("⌥⌘0", "Ctrl+Alt+0"),
    );
    add(
        OpenCodeDiffSettings,
        Icon::Settings,
        "打开代码与差异设置…",
        "Code & Diff Settings…",
        "",
    );
    add(
        SetMarkdownViewMode(MarkdownViewMode::Source),
        Icon::File,
        "Markdown 源码视图",
        "Markdown Source View",
        "",
    );
    add(
        SetMarkdownViewMode(MarkdownViewMode::Split),
        Icon::Compare,
        "Markdown 分屏预览",
        "Markdown Split Preview",
        "",
    );
    add(
        SetMarkdownViewMode(MarkdownViewMode::Preview),
        Icon::Eye,
        "Markdown 纯预览模式",
        "Markdown Preview Only",
        "",
    );
    add(
        ToggleMarkdownToc,
        Icon::ListTree,
        "显示 / 隐藏 Markdown 大纲",
        "Toggle Markdown Outline (TOC)",
        "",
    );
    if app_theme::is_light() {
        add(
            ToggleTheme,
            Icon::Eye,
            "切换为深色主题",
            "Switch to Dark Theme",
            "",
        );
    } else {
        add(
            ToggleTheme,
            Icon::Eye,
            "切换为浅色主题",
            "Switch to Light Theme",
            "",
        );
    }
    add(
        SetTheme(ThemePreference::System),
        Icon::Settings,
        "外观主题跟随系统",
        "Appearance: Follow System",
        "",
    );
    add(
        CustomizeAccentColor,
        Icon::Eye,
        "自定义界面强调色…",
        "Customize Accent Color…",
        "",
    );
    if app_theme::current_accent() != AccentColor::Default {
        add(
            ResetAccentColor,
            Icon::Rollback,
            "恢复默认青绿强调色",
            "Reset Accent Color to Teal",
            "",
        );
    }
    add(
        ReloadAll,
        Icon::Reload,
        "从磁盘重新加载全部状态",
        "Reload All from Disk",
        key_label("⌥⌘Y", "Ctrl+Alt+Y"),
    );
    add(
        OpenShortcuts,
        Icon::Eye,
        "查看快捷键一览…",
        "Keyboard Shortcuts…",
        "",
    );
    add(
        OpenAbout,
        Icon::RepoBook,
        "关于 GitHalo",
        "About GitHalo",
        "",
    );
    rows
}
