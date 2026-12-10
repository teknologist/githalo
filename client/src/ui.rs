// Shortcut hints are literals so tooltips and accessible labels agree without
// allocating a second translated string on each frame.
#[cfg(target_os = "macos")]
macro_rules! primary_key {
    () => {
        "⌘"
    };
    (shift) => {
        "⇧⌘"
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! primary_key {
    () => {
        "Ctrl+"
    };
    (shift) => {
        "Ctrl+Shift+"
    };
}

mod accent_picker;
mod admin;
mod app_menu;
mod branches;
mod change_menu;
mod cherry_pick;
#[cfg(target_os = "macos")]
mod cli_install;
mod code_editor;
mod components;
mod daily;
mod file_icons;
mod file_viewer;
mod graph;
mod history;
mod markdown_preview;
mod nested;
mod operations;
mod overlay;
mod rebase;
mod repo_ops;
mod shelf;
mod sidebar;
mod stash;
mod text_field;
mod toolbar;
mod updater_ui;
mod worktrees;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use githalo::branch_ops::{PullStrategy, RemoteOperation};
use githalo::code_style::{
    self, CodeLineHeight, CodeStyleSnapshot, DEFAULT_CODE_FONT_SIZE, DEFAULT_CODE_FONT_WEIGHT,
    DEFAULT_TAB_SIZE, MAX_CODE_FONT_SIZE, MIN_CODE_FONT_SIZE, normalize_code_font_size,
    normalize_font_weight, normalize_tab_size,
};
use githalo::i18n::{
    self, AppPreferences, AutoFetchInterval, AutoFetchScope, BranchClickMode,
    CommitDetailsPosition, LanguagePreference, MarkdownViewMode, is_zh,
    normalize_commit_details_bottom_height, normalize_ui_scale, tr,
};
use githalo::project_files;
use githalo::theme::{self as app_theme, AccentColor, ThemeMode, ThemePreference};
use githalo::workspace::{
    Action, AutoFetchConfig, DailyAction, GroupId, Panel, StashAction, Workspace, WorktreeId,
    database_path,
};
use githalo::worktree::WorktreeTarget;
use gpui::{
    AnyElement, App, ClipboardItem, Context, CursorStyle, Div, Entity, FocusHandle, Focusable,
    FontWeight, KeyBinding, ListAlignment, ListState, MouseButton, Pixels, Point, Role,
    ScrollStrategy, UniformListScrollHandle, Window, WindowAppearance, actions, div, prelude::*,
    px, rems, rgb,
};

use components::*;
use daily::DailyUi;
use history::HistoryDetails;
use overlay::{Dialog, MenuKind, Overlay, PendingDirtyAction, dialog_heading};
use shelf::ShelfUi;
use stash::StashUi;
use text_field::TextField;
use toolbar::PickerKind;
use worktrees::WorktreesUi;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub(super) enum StashSubTab {
    #[default]
    Stash,
    Shelf,
}

actions!(
    desktop,
    [
        Dismiss,
        Confirm,
        PaletteUp,
        PaletteDown,
        FocusNext,
        FocusPrevious,
        OpenCommandPalette,
        OpenCommit,
        TriggerPull,
        TriggerPush,
        FocusSearch,
        ToggleBranches,
        RenameSelectedBranch,
        DeleteSelectedBranch,
        SaveFile,
        CommitNow,
        CommitAndPushNow,
        LogSelectPrev,
        LogSelectNext,
        LogExtendPrev,
        LogExtendNext,
        LogSelectAll,
        ShowSelectedDiff,
        EditSelectedSource,
        ToggleMarkdownPreview,
        DiffCopy,
        DiffSelectAll,
        Quit
    ]
);

/// 独立状态栏悬停提示实体：鼠标滑过侧栏或工具按钮时仅局部重绘此提示条，不触发主窗口全量重绘。
struct HoveredHintBar {
    hint: Option<String>,
    fallback: Option<String>,
}

impl HoveredHintBar {
    fn new() -> Self {
        Self {
            hint: None,
            fallback: None,
        }
    }

    fn set_hint(&mut self, hint: Option<String>, cx: &mut Context<Self>) {
        if self.hint != hint {
            self.hint = hint;
            cx.notify();
        }
    }

    fn set_fallback(&mut self, fallback: Option<String>, cx: &mut Context<Self>) {
        if self.fallback != fallback {
            self.fallback = fallback;
            cx.notify();
        }
    }
}

impl Render for HoveredHintBar {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(hint) = &self.hint {
            div()
                .id("status-hovered-hint")
                .min_w_0()
                .flex_1()
                .text_color(rgb(theme().muted))
                .child(elide(hint.clone()))
                .into_any_element()
        } else if let Some(short) = &self.fallback {
            div()
                .id("status-path")
                .min_w_0()
                .flex_1()
                .child(elide(short.clone()))
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        }
    }
}

/// 串行后台偏好设置持久化通道：避免主线程磁盘阻塞，同时保证连续切换设置按序落盘。
fn enqueue_save_preferences(prefs: AppPreferences) {
    static TX: OnceLock<std::sync::mpsc::Sender<AppPreferences>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<AppPreferences>();
        let _ = std::thread::Builder::new()
            .name("githalo-prefs-writer".into())
            .spawn(move || {
                let path = AppPreferences::default_path();
                while let Ok(mut latest) = rx.recv() {
                    // 合并同一时刻连续排队的设置写入，只落盘最新状态。
                    while let Ok(next) = rx.try_recv() {
                        latest = next;
                    }
                    let _ = latest.save(&path);
                }
            });
        tx
    });
    let _ = tx.send(prefs);
}

pub fn bind_keys(cx: &mut App) {
    text_field::bind_keys(cx);
    code_editor::bind_keys(cx);
    app_menu::bind_keys(cx);
    let mod_key = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some("GitClient")),
        KeyBinding::new("enter", Confirm, Some("GroupNameDialog")),
        KeyBinding::new("enter", Confirm, Some("StashForm")),
        KeyBinding::new("enter", Confirm, Some("ToolbarPicker > TextField")),
        KeyBinding::new("up", PaletteUp, Some("ToolbarPicker > TextField")),
        KeyBinding::new("down", PaletteDown, Some("ToolbarPicker > TextField")),
        KeyBinding::new("tab", FocusNext, Some("GitClient")),
        KeyBinding::new("shift-tab", FocusPrevious, Some("GitClient")),
        KeyBinding::new(
            &format!("{mod_key}-shift-p"),
            OpenCommandPalette,
            Some("GitClient"),
        ),
        KeyBinding::new(&format!("{mod_key}-k"), OpenCommit, Some("GitClient")),
        KeyBinding::new(
            &format!("{mod_key}-shift-k"),
            TriggerPush,
            Some("GitClient"),
        ),
        KeyBinding::new(&format!("{mod_key}-t"), TriggerPull, Some("GitClient")),
        KeyBinding::new(&format!("{mod_key}-l"), FocusSearch, Some("GitClient")),
        KeyBinding::new(&format!("{mod_key}-b"), ToggleBranches, Some("GitClient")),
        KeyBinding::new(&format!("{mod_key}-s"), SaveFile, Some("GitClient")),
        KeyBinding::new(
            &format!("{mod_key}-enter"),
            CommitNow,
            Some("CommitMessageInput"),
        ),
        KeyBinding::new(
            &format!("{mod_key}-shift-enter"),
            CommitAndPushNow,
            Some("CommitMessageInput"),
        ),
        KeyBinding::new("f2", RenameSelectedBranch, Some("BranchesTree")),
        KeyBinding::new("backspace", DeleteSelectedBranch, Some("BranchesTree")),
        KeyBinding::new("delete", DeleteSelectedBranch, Some("BranchesTree")),
        KeyBinding::new("up", LogSelectPrev, Some("CommitLog")),
        KeyBinding::new("down", LogSelectNext, Some("CommitLog")),
        KeyBinding::new("shift-up", LogExtendPrev, Some("CommitLog")),
        KeyBinding::new("shift-down", LogExtendNext, Some("CommitLog")),
        KeyBinding::new(&format!("{mod_key}-a"), LogSelectAll, Some("CommitLog")),
        KeyBinding::new(&format!("{mod_key}-d"), ShowSelectedDiff, Some("GitClient")),
        KeyBinding::new(
            &format!("{mod_key}-down"),
            EditSelectedSource,
            Some("GitClient"),
        ),
        KeyBinding::new(
            &format!("{mod_key}-shift-v"),
            ToggleMarkdownPreview,
            Some("GitClient"),
        ),
        KeyBinding::new(&format!("{mod_key}-c"), DiffCopy, Some("GitClient")),
        KeyBinding::new(&format!("{mod_key}-a"), DiffSelectAll, Some("GitClient")),
        KeyBinding::new(&format!("{mod_key}-q"), Quit, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    app_menu::set_menus(cx, app_menu::AppMenuState::default());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FullscreenDiffSource {
    Commit,
    Working,
    Stash,
    Shelf,
    CustomTab(u64),
}

pub struct DesktopView {
    workspace: Workspace,
    focus: FocusHandle,
    overlay_focus: FocusHandle,
    log_focus: FocusHandle,
    search: Entity<TextField>,
    repo_filter: Entity<TextField>,
    repo_filter_mode: sidebar::RepoFilterMode,
    nested_visible_limits: BTreeMap<WorktreeId, usize>,
    nested_limits_version: u64,
    group_repo_order: BTreeMap<i64, Vec<i64>>,
    nested_repo_order: BTreeMap<i64, Vec<i64>>,
    repo_order_version: u64,
    sidebar_board_cache: sidebar::SidebarBoardCache,
    sidebar_list_state: ListState,
    recent_repos: Vec<i64>,
    adopt_nested_scroll: UniformListScrollHandle,
    overlay: Option<Overlay>,
    main_window: Option<gpui::AnyWindowHandle>,
    popup_menu: Option<gpui::WindowHandle<overlay::PopupMenuWindow>>,
    popup_menu_visible: bool,
    popup_menu_seq: u64,
    #[cfg(target_os = "macos")]
    popup_ns_window: Option<usize>,
    previous_focus: Option<FocusHandle>,
    notice: Option<String>,
    path_prompt_open: bool,
    sidebar_visible: bool,
    task_workspace_active: bool,
    compact_history_details: bool,
    remote_details_expanded: bool,
    sidebar_width: Option<Pixels>,
    sidebar_drag: Option<(Pixels, Pixels)>,
    preferred_group: Option<Option<GroupId>>,
    log_scroll: UniformListScrollHandle,
    change_scroll: UniformListScrollHandle,
    diff_scroll: UniformListScrollHandle,
    project_scroll: UniformListScrollHandle,
    history_details: HistoryDetails,
    custom_tabs: change_menu::CustomTabsUi,
    branches_ui: branches::BranchesPanelUi,
    file_viewer_ui: file_viewer::FileViewerUi,
    daily_ui: DailyUi,
    stash_ui: StashUi,
    shelf_ui: ShelfUi,
    worktrees_ui: WorktreesUi,
    pub(super) stash_sub_tab: StashSubTab,
    pub(super) compare_base: Option<(WorktreeId, String)>,
    settings_section: admin::SettingsSection,
    pub(super) language_pref: LanguagePreference,
    pub(super) theme_pref: ThemePreference,
    pub(super) accent_color: AccentColor,
    accent_picker: accent_picker::AccentPickerState,
    pub(super) ui_scale: u16,
    pub(super) code_font_size: u16,
    pub(super) code_line_height: CodeLineHeight,
    pub(super) code_font_family: String,
    pub(super) code_tab_size: u8,
    pub(super) diff_ignore_whitespace: bool,
    pub(super) diff_show_whitespace: bool,
    pub(super) editor_soft_wrap: bool,
    pub(super) editor_show_line_numbers: bool,
    pub(super) editor_show_git_markers: bool,
    pub(super) editor_show_inline_blame: bool,
    pub(super) monospace_fonts_cache: Option<Vec<String>>,
    pub(super) default_pull_strategy: PullStrategy,
    pub(super) show_commit_details: bool,
    pub(super) commit_details_position: CommitDetailsPosition,
    pub(super) commit_details_bottom_height: Pixels,
    pub(super) commit_details_bottom_drag: Option<(Pixels, Pixels)>,
    pub(super) diff_side_by_side: bool,
    pub(super) show_branches_panel: bool,
    pub(super) show_branches_drawer: bool,
    pub(super) branches_drawer_height: Pixels,
    pub(super) branches_drawer_drag: Option<(Pixels, Pixels)>,
    pub(super) branches_group_by_dir: bool,
    pub(super) branches_show_tags: bool,
    pub(super) branches_only_favorites: bool,
    pub(super) branches_click_mode: BranchClickMode,
    pub(super) favorite_branches: BTreeSet<String>,
    pub(super) commit_group_by_dir: bool,
    pub(super) commit_staging_view: bool,
    pub(super) commit_review_before: bool,
    pub(super) commit_sign_off: bool,
    pub(super) commit_no_verify: bool,
    pub(super) commit_show_conventional: bool,
    pub(super) markdown_view_mode: MarkdownViewMode,
    pub(super) markdown_show_toc: bool,
    pub(super) commit_diff_expanded: bool,
    pub(super) commit_diff_block_idx: usize,
    pub(super) fullscreen_diff: Option<FullscreenDiffSource>,
    pub(super) fullscreen_restore_full_context: Option<bool>,
    pub(super) fullscreen_pending_line: Option<usize>,
    active_diff_patch: Option<Weak<history::ParsedPatch>>,
    pub(super) commit_refs_expanded: bool,
    pub(super) multi_commit_details_expanded: bool,
    pub(super) multi_commit_details_height: Pixels,
    pub(super) multi_commit_details_drag: Option<(Pixels, Pixels)>,
    pub(super) pending_push_commit: Option<WorktreeTarget>,
    pub(super) pending_pull_after_switch: Option<(WorktreeTarget, OsString)>,
    hovered_hint_bar: Entity<HoveredHintBar>,
    allow_window_close: bool,
    pub(super) pending_open_new_branch: bool,
    pub(super) pending_open_stash_save: bool,
    /// Repository root requested from outside (command line / Finder); selected once it is registered.
    pending_open_root: Option<PathBuf>,
    /// Settings → Command line: install in progress / last result message.
    pub(super) cli_installing: bool,
    pub(super) cli_install_result: Option<Result<String, String>>,
    pub(super) auto_check_updates: bool,
    pub(super) auto_fetch_interval: AutoFetchInterval,
    pub(super) auto_fetch_scope: AutoFetchScope,
    window_active: bool,
    auto_fetch_generation: u64,
    pub(super) git_path: String,
    /// Interface font family (empty = platform default).
    pub(super) ui_font: String,
    pub(super) ui_font_weight: u16,
    pub(super) code_font_weight: u16,
    pub(super) repo_git_paths: BTreeMap<String, String>,
    pub(super) default_clone_dir: String,
    git_settings_generation: u64,
    pub(super) git_probe_seq: u64,
    pub(super) git_probing: bool,
    pub(super) git_probe_cache: Option<Result<githalo::git_env::GitProbeResult, String>>,
    pub(super) last_update_check_epoch: u64,
    pub(super) skipped_update_version: String,
    app_update: updater_ui::AppUpdateState,
    auto_update_generation: u64,
    last_activation_reload: Option<Instant>,
    suppress_activation_reload_until: Option<Instant>,
    last_handled_conflict_seq: u64,
}

fn should_reload_on_window_activation(
    now: Instant,
    last_reload: Option<Instant>,
    suppress_until: Option<Instant>,
    path_prompt_open: bool,
    popup_menu_visible: bool,
) -> bool {
    if path_prompt_open || popup_menu_visible {
        return false;
    }
    if suppress_until.is_some_and(|until| now < until) {
        return false;
    }
    last_reload.is_none_or(|prev| now.duration_since(prev) >= Duration::from_secs(3))
}

fn theme_mode_from_appearance(appearance: WindowAppearance) -> ThemeMode {
    match appearance {
        WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
        WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
    }
}

impl DesktopView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let prefs = AppPreferences::load(&AppPreferences::default_path());
        i18n::apply_preference(prefs.language);
        githalo::git_env::apply_settings(&githalo::git_env::GitBinarySettings::from_preferences(
            &prefs,
        ));
        let appearance_mode = theme_mode_from_appearance(window.appearance());
        app_theme::set_cached_system_theme(appearance_mode);
        let resolved_theme = match prefs.theme {
            ThemePreference::System => std::env::var("GITHALO_THEME")
                .ok()
                .and_then(|raw| app_theme::parse_theme_hint(&raw))
                .unwrap_or(appearance_mode),
            ThemePreference::Dark => ThemeMode::Dark,
            ThemePreference::Light => ThemeMode::Light,
        };
        app_theme::set_theme(resolved_theme);
        app_theme::set_accent(prefs.accent_color);
        let ui_scale = normalize_ui_scale(prefs.ui_scale);
        window.set_rem_size(px(16. * (ui_scale as f32 / 100.)));
        code_style::apply_code_style(&prefs.code_style_snapshot());
        let (mut workspace, updates) = Workspace::new(database_path());
        workspace.show_changes_to_parents = prefs.show_changes_to_parents;
        workspace.diff_ignore_whitespace = prefs.diff_ignore_whitespace;
        workspace.daily.diff_ignore_whitespace = prefs.diff_ignore_whitespace;
        workspace.stashes.diff_ignore_whitespace = prefs.diff_ignore_whitespace;
        workspace.dispatch(Action::ConfigureAutoFetch(AutoFetchConfig {
            interval: prefs.auto_fetch_interval,
            scope: prefs.auto_fetch_scope,
        }));
        let search = cx.new(|cx| {
            TextField::search(tr("搜索提交说明、哈希…", "Search commits or hashes…"), cx)
        });
        cx.subscribe(&search, |view, _, _: &text_field::Changed, cx| {
            view.log_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
            cx.notify();
        })
        .detach();
        let repo_filter = cx.new(|cx| {
            TextField::new(
                tr("搜索仓库或子仓…", "Filter repositories…"),
                String::new(),
                false,
                cx,
            )
        });
        cx.subscribe(&repo_filter, |_, _, _: &text_field::Changed, cx| {
            cx.notify();
        })
        .detach();
        cx.spawn(async move |view, cx| {
            while let Ok(first) = updates.recv().await {
                if view
                    .update(cx, |view, cx| {
                        view.workspace.apply(first);
                        // Drain already-queued updates in one batch so bursty background status
                        // completions coalesce into a single UI sync + repaint frame.
                        let mut drained = 1usize;
                        while drained < 128 {
                            match updates.try_recv() {
                                Ok(next) => {
                                    view.workspace.apply(next);
                                    drained += 1;
                                }
                                Err(_) => break,
                            }
                        }
                        view.sync_history_view(cx);
                        view.sync_branches_panel(None, cx);
                        view.ensure_branches_loaded_if_visible(cx);
                        view.sync_file_viewer(None, cx);
                        view.sync_daily_view(cx);
                        view.sync_stash_view(cx);
                        view.sync_shelf_view(cx);
                        view.sync_worktrees_view(cx);
                        view.sync_conflict_attention(cx);
                        view.preview_first_task_file();
                        view.sync_rebase_dialog(cx);
                        view.sync_worktree_sync_dialog(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let open_requests = open_request_channel().1.clone();
        cx.spawn(async move |view, cx| {
            while let Ok(path) = open_requests.recv().await {
                if view
                    .update(cx, |view, cx| view.open_external_path(path, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.observe_window_activation(window, |view, window, cx| {
            let active = window.is_window_active();
            view.window_active = active;
            if active {
                let now = Instant::now();
                let should_reload = should_reload_on_window_activation(
                    now,
                    view.last_activation_reload,
                    view.suppress_activation_reload_until,
                    view.path_prompt_open,
                    view.popup_menu_visible,
                );
                if should_reload {
                    view.last_activation_reload = Some(now);
                    view.dispatch(Action::RefreshActive, cx);
                    if view.auto_fetch_interval != AutoFetchInterval::Off {
                        view.dispatch(
                            Action::AutoFetchTick {
                                reset_stale_backoff: true,
                            },
                            cx,
                        );
                    }
                    view.maybe_auto_check_updates(cx);
                }
            }
        })
        .detach();
        let close_view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(view) = close_view.upgrade() else {
                return true;
            };
            view.update(cx, |view, cx| {
                if !view.allow_window_close && view.fullscreen_diff.is_some() {
                    view.exit_fullscreen_diff(window, cx);
                    return false;
                }
                if !view.allow_window_close && view.file_viewer_ui.has_dirty_editors(cx) {
                    view.open_confirmation(
                        Dialog::UnsavedChanges(PendingDirtyAction::CloseWindow),
                        window,
                        cx,
                    );
                    return false;
                }
                view.destroy_popup_menu(cx);
                true
            })
        });
        cx.observe_window_appearance(window, |view, window, cx| {
            let mode = theme_mode_from_appearance(window.appearance());
            app_theme::set_cached_system_theme(mode);
            if view.theme_pref == ThemePreference::System {
                view.apply_effective_theme(mode, cx);
            }
        })
        .detach();

        let hovered_hint_bar = cx.new(|_| HoveredHintBar::new());
        let branches_ui = branches::BranchesPanelUi::new(cx);
        let file_viewer_ui = file_viewer::FileViewerUi::new(window, cx);
        let worktrees_ui = worktrees::WorktreesUi::new(cx);
        let accent_picker = accent_picker::AccentPickerState::new(prefs.accent_color, window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut view = Self {
            workspace,
            focus,
            overlay_focus: cx.focus_handle(),
            log_focus: cx.focus_handle(),
            search,
            repo_filter,
            repo_filter_mode: sidebar::RepoFilterMode::All,
            nested_visible_limits: BTreeMap::new(),
            nested_limits_version: 0,
            group_repo_order: prefs.group_repo_order.clone(),
            nested_repo_order: prefs.nested_repo_order.clone(),
            repo_order_version: 0,
            sidebar_board_cache: sidebar::SidebarBoardCache::default(),
            sidebar_list_state: ListState::new(0, ListAlignment::Top, px(240.)),
            recent_repos: prefs.recent_repos,
            adopt_nested_scroll: UniformListScrollHandle::new(),
            overlay: None,
            main_window: Some(window.window_handle()),
            popup_menu: None,
            popup_menu_visible: false,
            popup_menu_seq: 0,
            #[cfg(target_os = "macos")]
            popup_ns_window: None,
            previous_focus: None,
            notice: None,
            path_prompt_open: false,
            sidebar_visible: true,
            task_workspace_active: false,
            compact_history_details: false,
            remote_details_expanded: false,
            sidebar_width: None,
            sidebar_drag: None,
            preferred_group: None,
            log_scroll: UniformListScrollHandle::new(),
            change_scroll: UniformListScrollHandle::new(),
            diff_scroll: UniformListScrollHandle::new(),
            project_scroll: UniformListScrollHandle::new(),
            history_details: HistoryDetails::default(),
            custom_tabs: change_menu::CustomTabsUi::default(),
            branches_ui,
            file_viewer_ui,
            daily_ui: DailyUi::default(),
            stash_ui: StashUi::default(),
            shelf_ui: ShelfUi::default(),
            worktrees_ui,
            stash_sub_tab: StashSubTab::Stash,
            compare_base: None,
            settings_section: admin::SettingsSection::Appearance,
            language_pref: prefs.language,
            theme_pref: prefs.theme,
            accent_color: prefs.accent_color,
            accent_picker,
            ui_scale,
            code_font_size: normalize_code_font_size(prefs.code_font_size),
            code_line_height: prefs.code_line_height,
            code_font_family: prefs.code_font_family,
            code_tab_size: normalize_tab_size(prefs.code_tab_size),
            diff_ignore_whitespace: prefs.diff_ignore_whitespace,
            diff_show_whitespace: prefs.diff_show_whitespace,
            editor_soft_wrap: prefs.editor_soft_wrap,
            editor_show_line_numbers: prefs.editor_show_line_numbers,
            editor_show_git_markers: prefs.editor_show_git_markers,
            editor_show_inline_blame: prefs.editor_show_inline_blame,
            monospace_fonts_cache: None,
            default_pull_strategy: prefs.pull_strategy,
            show_commit_details: prefs.show_commit_details,
            commit_details_position: prefs.commit_details_position,
            commit_details_bottom_height: px(f32::from(normalize_commit_details_bottom_height(
                prefs.commit_details_bottom_height,
            ))),
            commit_details_bottom_drag: None,
            diff_side_by_side: prefs.diff_side_by_side,
            show_branches_panel: prefs.show_branches_panel,
            show_branches_drawer: prefs.show_branches_drawer,
            branches_drawer_height: px(236.),
            branches_drawer_drag: None,
            branches_group_by_dir: prefs.branches_group_by_dir,
            branches_show_tags: prefs.branches_show_tags,
            branches_only_favorites: prefs.branches_only_favorites,
            branches_click_mode: prefs.branches_click_mode,
            favorite_branches: prefs.favorite_branches,
            commit_group_by_dir: prefs.commit_group_by_dir,
            commit_staging_view: prefs.commit_staging_view,
            commit_review_before: prefs.commit_review_before,
            commit_sign_off: prefs.commit_sign_off,
            commit_no_verify: prefs.commit_no_verify,
            commit_show_conventional: prefs.commit_show_conventional,
            markdown_view_mode: prefs.markdown_view_mode,
            markdown_show_toc: prefs.markdown_show_toc,
            commit_diff_expanded: false,
            commit_diff_block_idx: 0,
            fullscreen_diff: None,
            fullscreen_restore_full_context: None,
            fullscreen_pending_line: None,
            active_diff_patch: None,
            commit_refs_expanded: false,
            multi_commit_details_expanded: false,
            multi_commit_details_height: px(220.),
            multi_commit_details_drag: None,
            pending_push_commit: None,
            pending_pull_after_switch: None,
            hovered_hint_bar,
            allow_window_close: false,
            pending_open_new_branch: false,
            pending_open_stash_save: false,
            pending_open_root: None,
            cli_installing: false,
            cli_install_result: None,
            auto_check_updates: prefs.auto_check_updates,
            auto_fetch_interval: prefs.auto_fetch_interval,
            auto_fetch_scope: prefs.auto_fetch_scope,
            window_active: window.is_window_active(),
            auto_fetch_generation: 0,
            git_path: prefs.git_path,
            ui_font: prefs.ui_font,
            ui_font_weight: prefs.ui_font_weight,
            code_font_weight: prefs.code_font_weight,
            repo_git_paths: prefs.repo_git_paths,
            default_clone_dir: prefs.default_clone_dir,
            git_settings_generation: 0,
            git_probe_seq: 0,
            git_probing: false,
            git_probe_cache: None,
            last_update_check_epoch: prefs.last_update_check_epoch,
            skipped_update_version: prefs.skipped_update_version,
            app_update: updater_ui::AppUpdateState::Idle,
            auto_update_generation: 0,
            last_activation_reload: Some(Instant::now()),
            suppress_activation_reload_until: None,
            last_handled_conflict_seq: 0,
        };
        view.refresh_app_menus(cx);
        view.restart_auto_update_loop(true, cx);
        view.restart_auto_fetch_loop(cx);
        view.start_relative_time_ticker(cx);
        view
    }

    pub(super) fn suppress_activation_reload(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        self.suppress_activation_reload_until = Some(
            self.suppress_activation_reload_until
                .map_or(until, |prev| prev.max(until)),
        );
    }

    pub(super) fn set_hovered_hint(&mut self, hint: Option<String>, cx: &mut Context<Self>) {
        self.hovered_hint_bar
            .update(cx, |bar, cx| bar.set_hint(hint, cx));
    }

    pub(super) fn ensure_branches_loaded_if_visible(&mut self, cx: &mut Context<Self>) {
        let visible = self.show_branches_panel
            || (self.sidebar_visible
                && self.workspace.panel == Panel::Repositories
                && self.show_branches_drawer);
        if visible
            && self.active_worktree().is_some()
            && self.active_branch_snapshot().is_none()
            && !self.workspace.daily.branches_loading
        {
            self.workspace
                .dispatch(Action::Daily(DailyAction::LoadBranches));
            cx.notify();
        }
    }

    pub(super) fn save_preferences(&self) {
        let prefs = AppPreferences {
            language: self.language_pref,
            theme: self.theme_pref,
            accent_color: self.accent_color,
            ui_scale: self.ui_scale,
            code_font_size: normalize_code_font_size(self.code_font_size),
            code_line_height: self.code_line_height,
            code_font_family: self.code_font_family.clone(),
            code_tab_size: normalize_tab_size(self.code_tab_size),
            diff_ignore_whitespace: self.diff_ignore_whitespace,
            diff_show_whitespace: self.diff_show_whitespace,
            editor_soft_wrap: self.editor_soft_wrap,
            editor_show_line_numbers: self.editor_show_line_numbers,
            editor_show_git_markers: self.editor_show_git_markers,
            editor_show_inline_blame: self.editor_show_inline_blame,
            pull_strategy: self.default_pull_strategy,
            show_commit_details: self.show_commit_details,
            commit_details_position: self.commit_details_position,
            commit_details_bottom_height: normalize_commit_details_bottom_height(
                f32::from(self.commit_details_bottom_height).round() as u16,
            ),
            diff_side_by_side: self.diff_side_by_side,
            show_branches_panel: self.show_branches_panel,
            show_branches_drawer: self.show_branches_drawer,
            branches_group_by_dir: self.branches_group_by_dir,
            branches_show_tags: self.branches_show_tags,
            branches_only_favorites: self.branches_only_favorites,
            branches_click_mode: self.branches_click_mode,
            favorite_branches: self.favorite_branches.clone(),
            commit_group_by_dir: self.commit_group_by_dir,
            commit_staging_view: self.commit_staging_view,
            commit_review_before: self.commit_review_before,
            commit_sign_off: self.commit_sign_off,
            commit_no_verify: self.commit_no_verify,
            commit_show_conventional: self.commit_show_conventional,
            show_changes_to_parents: self.workspace.show_changes_to_parents,
            markdown_view_mode: self.markdown_view_mode,
            markdown_show_toc: self.markdown_show_toc,
            auto_check_updates: self.auto_check_updates,
            auto_fetch_interval: self.auto_fetch_interval,
            auto_fetch_scope: self.auto_fetch_scope,
            last_update_check_epoch: self.last_update_check_epoch,
            skipped_update_version: self.skipped_update_version.clone(),
            recent_repos: self.recent_repos.clone(),
            group_repo_order: self.group_repo_order.clone(),
            nested_repo_order: self.nested_repo_order.clone(),
            git_path: self.git_path.clone(),
            ui_font: self.ui_font.clone(),
            ui_font_weight: self.ui_font_weight,
            code_font_weight: self.code_font_weight,
            repo_git_paths: self.repo_git_paths.clone(),
            default_clone_dir: self.default_clone_dir.clone(),
        };
        enqueue_save_preferences(prefs);
    }

    pub(super) fn set_commit_details_position(
        &mut self,
        pos: CommitDetailsPosition,
        cx: &mut Context<Self>,
    ) {
        if self.commit_details_position != pos {
            self.commit_details_position = pos;
            self.save_preferences();
            self.refresh_app_menus(cx);
            cx.notify();
        }
    }

    pub(super) fn restart_auto_fetch_loop(&mut self, cx: &mut Context<Self>) {
        self.auto_fetch_generation = self.auto_fetch_generation.wrapping_add(1);
        let generation = self.auto_fetch_generation;
        if self.auto_fetch_interval == AutoFetchInterval::Off {
            return;
        }
        cx.spawn(async move |view, cx| {
            // 避开首屏加载 5 秒后再做首次静默检查，避免与启动首屏状态/历史争抢。
            cx.background_executor().timer(Duration::from_secs(5)).await;
            loop {
                let mut keep_going = false;
                let updated = view.update(cx, |view, cx| {
                    if view.auto_fetch_generation != generation
                        || view.auto_fetch_interval == AutoFetchInterval::Off
                    {
                        return;
                    }
                    keep_going = true;
                    if view.window_active && view.workspace.ready {
                        view.dispatch(
                            Action::AutoFetchTick {
                                reset_stale_backoff: false,
                            },
                            cx,
                        );
                    }
                });
                if updated.is_err() || !keep_going {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            }
        })
        .detach();
    }

    fn start_relative_time_ticker(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            let mut last_date = chrono::Local::now().date_naive();
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                let keep_going = view
                    .update(cx, |view, cx| {
                        if !view.window_active {
                            return;
                        }
                        let now = chrono::Local::now();
                        let today = now.date_naive();
                        let crossed_midnight = today != last_date;
                        last_date = today;
                        let has_recent_minute_commit =
                            view.workspace.commits.iter().take(32).any(|c| {
                                c.timestamp
                                    .is_some_and(|ts| (0..3720).contains(&(now.timestamp() - ts)))
                            });
                        if crossed_midnight || has_recent_minute_commit {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn set_auto_fetch_interval(
        &mut self,
        interval: AutoFetchInterval,
        cx: &mut Context<Self>,
    ) {
        if self.auto_fetch_interval == interval {
            return;
        }
        let prev = self.auto_fetch_interval;
        self.auto_fetch_interval = interval;
        self.save_preferences();
        self.dispatch(
            Action::ConfigureAutoFetch(AutoFetchConfig {
                interval: self.auto_fetch_interval,
                scope: self.auto_fetch_scope,
            }),
            cx,
        );
        self.restart_auto_fetch_loop(cx);
        let became_enabled = prev == AutoFetchInterval::Off && interval != AutoFetchInterval::Off;
        let shortened = matches!(
            (prev.duration(), interval.duration()),
            (Some(old), Some(new)) if new < old
        );
        if became_enabled || shortened {
            self.dispatch(
                Action::AutoFetchTick {
                    reset_stale_backoff: true,
                },
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn set_auto_fetch_scope(&mut self, scope: AutoFetchScope, cx: &mut Context<Self>) {
        if self.auto_fetch_scope == scope {
            return;
        }
        let widened = self.auto_fetch_scope == AutoFetchScope::ActiveRepo
            && scope == AutoFetchScope::ActiveAndVisibleTopLevel;
        self.auto_fetch_scope = scope;
        self.save_preferences();
        self.dispatch(
            Action::ConfigureAutoFetch(AutoFetchConfig {
                interval: self.auto_fetch_interval,
                scope: self.auto_fetch_scope,
            }),
            cx,
        );
        if widened && self.auto_fetch_interval != AutoFetchInterval::Off {
            self.dispatch(
                Action::AutoFetchTick {
                    reset_stale_backoff: true,
                },
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn set_ui_scale(&mut self, scale: u16, window: &mut Window, cx: &mut Context<Self>) {
        let normalized = normalize_ui_scale(scale);
        if self.ui_scale != normalized {
            self.ui_scale = normalized;
            window.set_rem_size(px(16. * (normalized as f32 / 100.)));
            self.sidebar_list_state.remeasure();
            self.file_viewer_ui.remeasure_previews(cx);
            self.save_preferences();
            self.refresh_app_menus(cx);
            cx.notify();
        }
    }

    pub(super) fn set_ui_font(&mut self, name: String, cx: &mut Context<Self>) {
        let name = name.trim().to_owned();
        if self.ui_font != name {
            self.ui_font = name;
            self.sidebar_list_state.remeasure();
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_ui_font_weight(&mut self, weight: u16, cx: &mut Context<Self>) {
        let weight = normalize_font_weight(weight);
        if self.ui_font_weight != weight {
            self.ui_font_weight = weight;
            self.sidebar_list_state.remeasure();
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_code_font_weight(&mut self, weight: u16, cx: &mut Context<Self>) {
        let weight = normalize_font_weight(weight);
        if self.code_font_weight != weight {
            self.code_font_weight = weight;
            self.sync_code_style_global();
            self.notify_code_views_style_changed(cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn step_ui_scale(
        &mut self,
        delta: i16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = (self.ui_scale as i16 + delta).clamp(90, 130) as u16;
        self.set_ui_scale(next, window, cx);
    }

    pub(super) fn set_diff_side_by_side(&mut self, side_by_side: bool, cx: &mut Context<Self>) {
        if self.diff_side_by_side != side_by_side {
            self.diff_side_by_side = side_by_side;
            self.save_preferences();
            self.refresh_app_menus(cx);
            cx.notify();
        }
    }

    fn sync_code_style_global(&self) {
        code_style::apply_code_style(&CodeStyleSnapshot {
            font_size: self.code_font_size,
            font_weight: self.code_font_weight,
            line_height: self.code_line_height,
            font_family: self.code_font_family.clone(),
            tab_size: self.code_tab_size,
            show_whitespace: self.diff_show_whitespace,
            editor_soft_wrap: self.editor_soft_wrap,
            editor_show_line_numbers: self.editor_show_line_numbers,
            editor_show_git_markers: self.editor_show_git_markers,
            editor_show_inline_blame: self.editor_show_inline_blame,
        });
    }

    fn notify_code_views_style_changed(&mut self, cx: &mut Context<Self>) {
        self.file_viewer_ui.invalidate_editor_layouts(cx);
        self.custom_tabs.invalidate_editor_layouts(cx);
        self.file_viewer_ui.remeasure_previews(cx);
    }

    pub(super) fn ensure_monospace_fonts_cached(&mut self, window: &Window) {
        if self.monospace_fonts_cache.is_none() {
            let all = window.text_system().all_font_names();
            self.monospace_fonts_cache = Some(code_style::filter_monospace_fonts(&all));
        }
    }

    pub(super) fn set_code_font_size(&mut self, size: u16, cx: &mut Context<Self>) {
        let normalized = normalize_code_font_size(size);
        if self.code_font_size != normalized {
            self.code_font_size = normalized;
            self.sync_code_style_global();
            self.notify_code_views_style_changed(cx);
            self.save_preferences();
            self.refresh_app_menus(cx);
            cx.notify();
        }
    }

    pub(super) fn step_code_font_size(&mut self, delta: i16, cx: &mut Context<Self>) {
        let next = (self.code_font_size as i16 + delta)
            .clamp(MIN_CODE_FONT_SIZE as i16, MAX_CODE_FONT_SIZE as i16) as u16;
        self.set_code_font_size(next, cx);
    }

    pub(super) fn set_code_line_height(&mut self, lh: CodeLineHeight, cx: &mut Context<Self>) {
        if self.code_line_height != lh {
            self.code_line_height = lh;
            self.sync_code_style_global();
            self.notify_code_views_style_changed(cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_code_font_family(&mut self, family: String, cx: &mut Context<Self>) {
        let trimmed = family.trim().to_owned();
        if self.code_font_family != trimmed {
            self.code_font_family = trimmed;
            self.sync_code_style_global();
            self.notify_code_views_style_changed(cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_code_tab_size(&mut self, tab_size: u8, cx: &mut Context<Self>) {
        let normalized = normalize_tab_size(tab_size);
        if self.code_tab_size != normalized {
            self.code_tab_size = normalized;
            self.sync_code_style_global();
            self.rebuild_active_patches_for_tab_size(cx);
            self.notify_code_views_style_changed(cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn reset_code_typography(&mut self, cx: &mut Context<Self>) {
        let tab_changed = self.code_tab_size != DEFAULT_TAB_SIZE;
        self.code_font_size = DEFAULT_CODE_FONT_SIZE;
        self.code_font_weight = DEFAULT_CODE_FONT_WEIGHT;
        self.code_line_height = CodeLineHeight::Default;
        self.code_font_family.clear();
        self.code_tab_size = DEFAULT_TAB_SIZE;
        self.sync_code_style_global();
        if tab_changed {
            self.rebuild_active_patches_for_tab_size(cx);
        }
        self.notify_code_views_style_changed(cx);
        self.save_preferences();
        self.refresh_app_menus(cx);
        cx.notify();
    }

    fn rebuild_active_patches_for_tab_size(&mut self, cx: &mut Context<Self>) {
        self.sync_history_view(cx);
        self.rebuild_daily_patches_for_tab_size(cx);
        self.rebuild_stash_patch_for_tab_size(cx);
        self.rebuild_shelf_patch_for_tab_size(cx);
        self.rebuild_custom_diff_patches_for_tab_size(cx);
    }

    pub(super) fn set_diff_ignore_whitespace(&mut self, ignore: bool, cx: &mut Context<Self>) {
        if self.diff_ignore_whitespace != ignore {
            self.diff_ignore_whitespace = ignore;
            self.dispatch(Action::SetDiffIgnoreWhitespace(ignore), cx);
            self.refresh_all_custom_diff_tabs(cx);
            self.save_preferences();
            self.refresh_app_menus(cx);
            cx.notify();
        }
    }

    pub(super) fn set_diff_show_whitespace(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.diff_show_whitespace != show {
            self.diff_show_whitespace = show;
            self.sync_code_style_global();
            self.notify_code_views_style_changed(cx);
            self.save_preferences();
            self.refresh_app_menus(cx);
            cx.notify();
        }
    }

    pub(super) fn record_editor_default_soft_wrap(&mut self, on: bool) {
        if self.editor_soft_wrap != on {
            self.editor_soft_wrap = on;
            self.sync_code_style_global();
            self.save_preferences();
        }
    }

    pub(super) fn record_editor_default_line_numbers(&mut self, on: bool) {
        if self.editor_show_line_numbers != on {
            self.editor_show_line_numbers = on;
            self.sync_code_style_global();
            self.save_preferences();
        }
    }

    pub(super) fn record_editor_default_git_markers(&mut self, on: bool) {
        if self.editor_show_git_markers != on {
            self.editor_show_git_markers = on;
            self.sync_code_style_global();
            self.save_preferences();
        }
    }

    pub(super) fn record_editor_default_inline_blame(&mut self, on: bool) {
        if self.editor_show_inline_blame != on {
            self.editor_show_inline_blame = on;
            self.sync_code_style_global();
            self.save_preferences();
        }
    }

    pub(super) fn set_editor_default_soft_wrap(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.editor_soft_wrap != on {
            self.editor_soft_wrap = on;
            self.sync_code_style_global();
            self.file_viewer_ui.set_editors_soft_wrap(on, cx);
            self.custom_tabs.set_editors_soft_wrap(on, cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_editor_default_line_numbers(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.editor_show_line_numbers != on {
            self.editor_show_line_numbers = on;
            self.sync_code_style_global();
            self.file_viewer_ui.set_editors_line_numbers(on, cx);
            self.custom_tabs.set_editors_line_numbers(on, cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_editor_default_git_markers(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.editor_show_git_markers != on {
            self.editor_show_git_markers = on;
            self.sync_code_style_global();
            self.file_viewer_ui.set_editors_git_markers(on, cx);
            self.custom_tabs.set_editors_git_markers(on, cx);
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_editor_default_inline_blame(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.editor_show_inline_blame != on {
            self.editor_show_inline_blame = on;
            self.sync_code_style_global();
            let paths = self.file_viewer_ui.set_editors_inline_blame(on, cx);
            if on {
                for path in paths {
                    let needs_load = self
                        .workspace
                        .open_project_files
                        .iter()
                        .find(|f| f.path == path)
                        .is_some_and(|f| f.inline_blame.is_none() && !f.inline_blame_loading);
                    if needs_load {
                        self.dispatch(Action::LoadProjectFileBlame(path), cx);
                    }
                }
            }
            self.save_preferences();
            cx.notify();
        }
    }

    pub(super) fn set_markdown_view_mode(
        &mut self,
        mode: MarkdownViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.markdown_view_mode == mode {
            return;
        }
        self.markdown_view_mode = mode;
        if mode != MarkdownViewMode::Source
            && let Some(active_path) = self.workspace.active_project_file.clone()
        {
            self.ensure_markdown_preview_for_path(&active_path, window, cx);
        }
        if mode == MarkdownViewMode::Preview {
            self.file_viewer_ui.find_bar_open = false;
            self.file_viewer_ui.replace_bar_open = false;
            self.file_viewer_ui.goto_bar_open = false;
            self.focus.focus(window, cx);
        }
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn toggle_markdown_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_active_md = self
            .workspace
            .active_project_file
            .as_deref()
            .is_some_and(githalo::markdown::is_markdown_path);
        if !is_active_md {
            return;
        }
        let next = match self.markdown_view_mode {
            MarkdownViewMode::Split => MarkdownViewMode::Preview,
            MarkdownViewMode::Preview | MarkdownViewMode::Source => MarkdownViewMode::Split,
        };
        self.set_markdown_view_mode(next, window, cx);
    }

    pub(super) fn toggle_markdown_toc(&mut self, cx: &mut Context<Self>) {
        self.markdown_show_toc = !self.markdown_show_toc;
        self.file_viewer_ui
            .set_markdown_toc_visible(self.markdown_show_toc, cx);
        self.save_preferences();
        cx.notify();
    }

    pub(super) fn diff_mode_toggle(&self, id: &'static str, cx: &mut Context<Self>) -> Div {
        let split = self.diff_side_by_side;
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(theme().border))
            .bg(rgb(theme().chrome))
            .p(px(1.5))
            .child(
                div()
                    .id((id, 0usize))
                    .role(Role::Button)
                    .aria_selected(split)
                    .aria_label(tr("左右对比", "Side by side"))
                    .tab_index(0)
                    .h(rems(1.375))
                    .px(px(8.))
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .text_size(rems(0.75))
                    .bg(rgb(if split {
                        theme().select_soft
                    } else {
                        theme().chrome
                    }))
                    .text_color(rgb(if split { theme().text } else { theme().subtle }))
                    .when(split, |s| s.font_weight(FontWeight::MEDIUM))
                    .hover(|s| s.text_color(rgb(theme().text)))
                    .child(tr("左右对比", "Split"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.set_diff_side_by_side(true, cx);
                    })),
            )
            .child(
                div()
                    .id((id, 1usize))
                    .role(Role::Button)
                    .aria_selected(!split)
                    .aria_label(tr("统一视图", "Unified diff"))
                    .tab_index(0)
                    .h(rems(1.375))
                    .px(px(8.))
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .text_size(rems(0.75))
                    .bg(rgb(if !split {
                        theme().select_soft
                    } else {
                        theme().chrome
                    }))
                    .text_color(rgb(if !split { theme().text } else { theme().subtle }))
                    .when(!split, |s| s.font_weight(FontWeight::MEDIUM))
                    .hover(|s| s.text_color(rgb(theme().text)))
                    .child(tr("统一视图", "Unified"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.set_diff_side_by_side(false, cx);
                    })),
            )
    }

    pub(super) fn diff_context_toggle(
        &self,
        id: &'static str,
        full_context: bool,
        enabled: bool,
        disabled_tip: Option<&'static str>,
        on_change: impl Fn(&mut Self, bool, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let on_change = Rc::new(on_change);
        let on_full = on_change.clone();
        let on_changes = on_change;
        let t = theme();
        let mut group = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.chrome))
            .p(px(1.5))
            .when(!enabled, |row| row.opacity(0.45));
        let full_btn = div()
            .id((id, 0usize))
            .role(Role::Button)
            .aria_selected(full_context && enabled)
            .aria_label(tr("完整代码", "Full File"))
            .tab_index(0)
            .h(rems(1.375))
            .px(px(8.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .text_size(rems(0.75))
            .bg(rgb(if full_context && enabled {
                t.brand_bg
            } else {
                t.chrome
            }))
            .text_color(rgb(if full_context && enabled {
                t.brand_text
            } else {
                t.subtle
            }))
            .when(full_context && enabled, |s| {
                s.font_weight(FontWeight::MEDIUM)
            })
            .when(enabled, |btn| {
                btn.tooltip(tooltip(
                    tr(
                        "展示文件完整源码与上下文",
                        "Show full file contents with complete context",
                    )
                    .to_owned(),
                ))
                .hover(move |s| s.text_color(rgb(t.text)))
                .on_click(cx.listener(move |view, _, _, cx| {
                    on_full(view, true, cx);
                }))
            })
            .when(!enabled, |btn| {
                btn.when_some(disabled_tip, |b, tip| b.tooltip(tooltip(tip.to_owned())))
            })
            .child(tr("完整代码", "Full File"));
        let changes_btn = div()
            .id((id, 1usize))
            .role(Role::Button)
            .aria_selected(!full_context || !enabled)
            .aria_label(tr("仅看差异", "Changes Only"))
            .tab_index(0)
            .h(rems(1.375))
            .px(px(8.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .text_size(rems(0.75))
            .bg(rgb(if !full_context || !enabled {
                t.select_soft
            } else {
                t.chrome
            }))
            .text_color(rgb(if !full_context || !enabled {
                t.text
            } else {
                t.subtle
            }))
            .when(!full_context || !enabled, |s| {
                s.font_weight(FontWeight::MEDIUM)
            })
            .when(enabled, |btn| {
                btn.tooltip(tooltip(
                    tr(
                        "仅展示差异代码块及附近 3 行上下文",
                        "Show only changed hunks with compact 3-line context",
                    )
                    .to_owned(),
                ))
                .hover(move |s| s.text_color(rgb(t.text)))
                .on_click(cx.listener(move |view, _, _, cx| {
                    on_changes(view, false, cx);
                }))
            })
            .child(tr("仅看差异", "Changes"));
        group = group.child(full_btn).child(changes_btn);
        group
    }

    pub(super) fn diff_whitespace_controls(
        &self,
        id: &'static str,
        allow_ignore_ws: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = theme();
        let ignore_on = self.diff_ignore_whitespace;
        let show_on = self.diff_show_whitespace;
        let mut group = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.chrome))
            .p(px(1.5))
            .gap(px(1.5));

        if allow_ignore_ws {
            group = group.child(
                div()
                    .id((id, 0usize))
                    .role(Role::Button)
                    .aria_selected(ignore_on)
                    .aria_label(tr("忽略空白变更", "Ignore Whitespace Changes"))
                    .tab_index(0)
                    .h(rems(1.375))
                    .px(px(7.))
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .text_size(rems(0.75))
                    .bg(rgb(if ignore_on { t.brand_bg } else { t.chrome }))
                    .text_color(rgb(if ignore_on { t.brand_text } else { t.subtle }))
                    .when(ignore_on, |s| s.font_weight(FontWeight::MEDIUM))
                    .tooltip(tooltip(
                        tr(
                            "忽略空格、制表符与缩进变化（--ignore-all-space）",
                            "Ignore all whitespace and indentation changes (--ignore-all-space)",
                        )
                        .to_owned(),
                    ))
                    .hover(move |s| s.text_color(rgb(t.text)))
                    .child(tr("忽略空白", "Ignore WS"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.set_diff_ignore_whitespace(!view.diff_ignore_whitespace, cx);
                    })),
            );
        }

        group.child(
            div()
                .id((id, 1usize))
                .role(Role::Button)
                .aria_selected(show_on)
                .aria_label(tr("显示空白字符", "Show Whitespace Characters"))
                .tab_index(0)
                .h(rems(1.375))
                .px(px(7.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .text_size(rems(0.75))
                .bg(rgb(if show_on { t.brand_bg } else { t.chrome }))
                .text_color(rgb(if show_on { t.brand_text } else { t.subtle }))
                .when(show_on, |s| s.font_weight(FontWeight::MEDIUM))
                .tooltip(tooltip(
                    tr(
                        "可视化显示空格（·）、制表符（→）与行尾空白",
                        "Visualize spaces (·), tabs (→), and trailing whitespace",
                    )
                    .to_owned(),
                ))
                .hover(move |s| s.text_color(rgb(t.text)))
                .child(tr("空白符", "WS"))
                .on_click(cx.listener(|view, _, _, cx| {
                    view.set_diff_show_whitespace(!view.diff_show_whitespace, cx);
                })),
        )
    }

    pub(super) fn diff_ignored_whitespace_empty(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .px(px(24.))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(rgb(theme().muted))
                    .child(tr(
                        "此文件仅包含空白字符或缩进变更（已开启「忽略空白」）",
                        "Only whitespace or indentation changes in this file (Ignore Whitespace is active)",
                    )),
            )
            .child(
                text_button((id, 0usize), tr("显示全部差异", "Show All Changes"), true).on_click(
                    cx.listener(|view, _, _, cx| {
                        view.set_diff_ignore_whitespace(false, cx);
                    }),
                ),
            )
            .into_any_element()
    }

    pub(super) fn fullscreen_header_shell(&self, cx: &mut Context<Self>) -> Div {
        div()
            .h(rems(toolbar::TITLEBAR_HEIGHT))
            .flex_shrink_0()
            .pl(px(toolbar::TITLEBAR_LEFT))
            .pr(px(toolbar::TITLEBAR_RIGHT))
            .flex()
            .items_center()
            .gap(px(6.))
            .bg(rgb(theme().chrome))
            .border_b_1()
            .border_color(rgb(theme().border))
            .child(self.fullscreen_back_button(cx))
            .child(vertical_rule())
    }

    pub(super) fn fullscreen_drag_region(&self) -> Div {
        div()
            .flex_1()
            .h_full()
            .min_w(px(32.))
            .flex()
            .items_center()
            .gap(px(6.))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |event, window, _| {
                if cfg!(target_os = "macos") {
                    if event.click_count == 2 {
                        window.titlebar_double_click();
                    } else {
                        window.start_window_move();
                    }
                }
            })
    }

    fn fullscreen_back_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let t = theme();
        div()
            .id("exit-fullscreen-diff")
            .role(Role::Button)
            .aria_label(tr("返回", "Back"))
            .tab_index(0)
            .tooltip(tooltip(
                tr(
                    "返回主界面 · 退出全屏 (Esc)",
                    "Back to main view · Exit Fullscreen (Esc)",
                )
                .to_owned(),
            ))
            .h(px(23.))
            .pl(px(5.))
            .pr(px(8.))
            .gap(px(3.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(t.border_strong))
            .bg(rgb(t.card))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(t.text))
            .hover(move |s| s.bg(rgb(t.hover)))
            .focus_visible(move |s| s.border_color(rgb(t.brand)))
            .child(icon_sized(Icon::ChevronLeft, t.muted, 13.))
            .child(tr("返回", "Back"))
            .on_click(cx.listener(|view, _, window, cx| {
                view.exit_fullscreen_diff(window, cx);
            }))
    }

    fn source_current_full_context(&self, source: FullscreenDiffSource) -> bool {
        match source {
            FullscreenDiffSource::Commit => self.workspace.diff_full_context,
            FullscreenDiffSource::Working => self.workspace.daily.diff_full_context,
            FullscreenDiffSource::Stash => self.workspace.stashes.diff_full_context,
            FullscreenDiffSource::Shelf => false,
            FullscreenDiffSource::CustomTab(tab_id) => self.custom_diff_tab_full_context(tab_id),
        }
    }

    fn set_fullscreen_source_full_context(
        &mut self,
        source: FullscreenDiffSource,
        full_context: bool,
        cx: &mut Context<Self>,
    ) {
        match source {
            FullscreenDiffSource::Commit => {
                self.dispatch(Action::SetDiffFullContext(full_context), cx);
            }
            FullscreenDiffSource::Working => {
                self.dispatch(
                    Action::Daily(DailyAction::SetDiffFullContext(full_context)),
                    cx,
                );
            }
            FullscreenDiffSource::Stash => {
                self.dispatch(
                    Action::Stash(Box::new(StashAction::SetDiffFullContext(full_context))),
                    cx,
                );
            }
            FullscreenDiffSource::Shelf => {}
            FullscreenDiffSource::CustomTab(tab_id) => {
                self.set_custom_diff_full_context(tab_id, full_context, cx);
            }
        }
    }

    pub(super) fn enter_fullscreen_diff(
        &mut self,
        source: FullscreenDiffSource,
        full_context: bool,
        target_line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_full = self.source_current_full_context(source);
        if self.fullscreen_diff.is_none() {
            self.fullscreen_restore_full_context = Some(prev_full);
        }
        self.fullscreen_diff = Some(source);
        self.fullscreen_pending_line = target_line;
        if prev_full != full_context {
            self.set_fullscreen_source_full_context(source, full_context, cx);
        } else {
            self.apply_pending_fullscreen_scroll(source);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn exit_fullscreen_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.fullscreen_diff.take();
        let restore = self.fullscreen_restore_full_context.take();
        self.fullscreen_pending_line = None;
        if let (Some(src), Some(false)) = (source, restore) {
            self.set_fullscreen_source_full_context(src, false, cx);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn apply_pending_fullscreen_scroll(&mut self, source: FullscreenDiffSource) {
        if self.fullscreen_diff != Some(source) {
            return;
        }
        let Some(target_line) = self.fullscreen_pending_line else {
            return;
        };
        match source {
            FullscreenDiffSource::Commit => {
                if !self.workspace.diff_loading
                    && let Some(patch) = self.history_details.patch_ref()
                    && let Some(row) =
                        patch.row_for_new_line(target_line, self.diff_side_by_side, true)
                {
                    self.diff_scroll.scroll_to_item(row, ScrollStrategy::Center);
                    self.fullscreen_pending_line = None;
                }
            }
            FullscreenDiffSource::Working => {
                self.scroll_fullscreen_working_diff_to_line(target_line);
            }
            FullscreenDiffSource::Stash => {
                self.scroll_fullscreen_stash_diff_to_line(target_line);
            }
            FullscreenDiffSource::Shelf => {
                self.scroll_fullscreen_shelf_diff_to_line(target_line);
            }
            FullscreenDiffSource::CustomTab(tab_id) => {
                self.scroll_fullscreen_custom_diff_to_line(tab_id, target_line);
            }
        }
    }

    fn render_fullscreen_diff(&self, source: FullscreenDiffSource, cx: &mut Context<Self>) -> Div {
        match source {
            FullscreenDiffSource::Commit => self.render_fullscreen_commit_diff(cx),
            FullscreenDiffSource::Working => self.render_fullscreen_working_diff(cx),
            FullscreenDiffSource::Stash => self.render_fullscreen_stash_diff(cx),
            FullscreenDiffSource::Shelf => self.render_fullscreen_shelf_diff(cx),
            FullscreenDiffSource::CustomTab(tab_id) => {
                self.render_fullscreen_custom_diff(tab_id, cx)
            }
        }
    }

    fn diff_selection_host(&self, cx: &mut Context<Self>) -> history::DiffSelectionHost {
        let activate_view = cx.entity().downgrade();
        let menu_view = cx.entity().downgrade();
        history::DiffSelectionHost {
            on_activate: Rc::new(move |patch, window, app| {
                let _ = activate_view.update(app, |view, cx| {
                    view.activate_diff_patch(patch, window, cx);
                });
            }),
            on_context_menu: Rc::new(move |patch, side, clicked_row, anchor, window, app| {
                let _ = menu_view.update(app, |view, cx| {
                    view.open_diff_text_menu(patch, side, clicked_row, anchor, window, cx);
                });
            }),
        }
    }

    fn activate_diff_patch(
        &mut self,
        patch: &Rc<history::ParsedPatch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev) = self.active_diff_patch.as_ref().and_then(Weak::upgrade)
            && !Rc::ptr_eq(&prev, patch)
        {
            prev.selection.clear();
        }
        self.active_diff_patch = Some(Rc::downgrade(patch));
        self.focus.focus(window, cx);
    }

    fn custom_diff_patch_by_id(&self, tab_id: u64) -> Option<Rc<history::ParsedPatch>> {
        self.custom_tabs
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|tab| match &tab.kind {
                change_menu::CustomMainTabKind::Diff { patch, .. } => patch.clone(),
                change_menu::CustomMainTabKind::RepoVersion { .. } => None,
            })
    }

    fn resolve_active_diff_patch(&self) -> Option<Rc<history::ParsedPatch>> {
        if let Some(source) = self.fullscreen_diff {
            return match source {
                FullscreenDiffSource::Commit => self.history_details.patch_rc(),
                FullscreenDiffSource::Working => self.daily_ui.working_patch_rc(),
                FullscreenDiffSource::Stash => self.stash_ui.patch_rc(),
                FullscreenDiffSource::Shelf => self.shelf_ui.patch_rc(),
                FullscreenDiffSource::CustomTab(tab_id) => self.custom_diff_patch_by_id(tab_id),
            };
        }
        if let Some(active_id) = self.custom_tabs.active_id {
            return self.custom_diff_patch_by_id(active_id);
        }
        let candidates = [
            self.history_details.patch_rc(),
            self.daily_ui.working_patch_rc(),
            self.stash_ui.patch_rc(),
            self.shelf_ui.patch_rc(),
        ];
        if let Some(active) = self.active_diff_patch.as_ref().and_then(Weak::upgrade)
            && candidates
                .iter()
                .flatten()
                .any(|cand| Rc::ptr_eq(cand, &active))
        {
            return Some(active);
        }
        match self.workspace.panel {
            Panel::Commit => self.daily_ui.working_patch_rc(),
            Panel::Stash => match self.stash_sub_tab {
                StashSubTab::Stash => self.stash_ui.patch_rc(),
                StashSubTab::Shelf => self.shelf_ui.patch_rc(),
            },
            _ => self.history_details.patch_rc(),
        }
    }

    pub(super) fn copy_diff_text_to_clipboard(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        let line_count = text.split('\n').count();
        self.notice = Some(if line_count > 1 {
            if is_zh() {
                format!("已复制 {line_count} 行代码")
            } else {
                format!("Copied {line_count} lines")
            }
        } else {
            tr("已复制选中代码", "Copied selection").to_owned()
        });
        cx.notify();
    }

    pub(super) fn try_copy_diff_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(patch) = self.resolve_active_diff_patch() else {
            return false;
        };
        if let Some(text) = patch.selected_text() {
            self.copy_diff_text_to_clipboard(text, cx);
            return true;
        }
        if let Some((side, row)) = patch.selection.caret_row()
            && let Some(line) = patch.code_line_at(side, row)
        {
            self.copy_diff_text_to_clipboard(line, cx);
            return true;
        }
        false
    }

    pub(super) fn try_select_all_diff(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(patch) = self.resolve_active_diff_patch() else {
            return false;
        };
        let preferred_side = if !self.diff_side_by_side {
            history::DiffSelectionSide::Unified
        } else {
            patch
                .selection
                .active_side()
                .filter(|s| {
                    matches!(
                        s,
                        history::DiffSelectionSide::SplitLeft
                            | history::DiffSelectionSide::SplitRight
                    )
                })
                .unwrap_or(history::DiffSelectionSide::SplitRight)
        };
        if patch.select_all_for_side(preferred_side) {
            cx.notify();
            return true;
        }
        if self.diff_side_by_side
            && preferred_side == history::DiffSelectionSide::SplitRight
            && patch.select_all_for_side(history::DiffSelectionSide::SplitLeft)
        {
            cx.notify();
            return true;
        }
        false
    }

    fn open_diff_text_menu(
        &mut self,
        patch: Rc<history::ParsedPatch>,
        side: history::DiffSelectionSide,
        clicked_row: Option<usize>,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some() {
            return;
        }
        self.open_menu(
            MenuKind::DiffText {
                patch,
                side,
                clicked_row,
            },
            anchor,
            window,
            cx,
        );
    }

    pub(super) fn set_theme(
        &mut self,
        pref: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_pref = pref;
        let window_override = match pref {
            ThemePreference::System => None,
            ThemePreference::Dark => Some(WindowAppearance::Dark),
            ThemePreference::Light => Some(WindowAppearance::Light),
        };
        cx.set_window_appearance(window_override);
        let mode = match pref {
            ThemePreference::System => {
                // On macOS clearing the override may notify `observe_window_appearance` asynchronously;
                // resolve synchronously via OS preference so the UI updates on the exact same frame.
                if cfg!(target_os = "macos") {
                    app_theme::detect_system_theme()
                } else {
                    theme_mode_from_appearance(window.appearance())
                }
            }
            ThemePreference::Dark => ThemeMode::Dark,
            ThemePreference::Light => ThemeMode::Light,
        };
        self.save_preferences();
        self.apply_effective_theme(mode, cx);
        self.refresh_app_menus(cx);
        cx.notify();
    }

    pub(super) fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = if app_theme::is_light() {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        };
        self.set_theme(next, window, cx);
    }

    fn apply_effective_theme(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        if app_theme::current_theme() == mode {
            return;
        }
        app_theme::set_theme(mode);
        if self.accent_color == AccentColor::Default {
            self.accent_picker.sync_from_accent(self.accent_color, cx);
        }
        self.file_viewer_ui.rehighlight_all(cx);
        self.rehighlight_custom_tabs(cx);
        if let Some((patch, job)) = self.history_details.rehighlight_patch() {
            self.schedule_patch_highlight(&patch, Some(job), cx);
        }
        let (working_job, review_job) = self.daily_ui.rehighlight_patches();
        if let (Some(patch), Some(job)) = (self.daily_ui.working_patch_ref(), working_job) {
            self.schedule_patch_highlight(patch, Some(job), cx);
        }
        if let Some((patch, job)) = review_job {
            self.schedule_patch_highlight(&patch, Some(job), cx);
        }
        if let Some((patch, job)) = self.stash_ui.rehighlight_patch() {
            self.schedule_patch_highlight(&patch, Some(job), cx);
        }
        if let Some((patch, job)) = self.shelf_ui.rehighlight_patch() {
            self.schedule_patch_highlight(&patch, Some(job), cx);
        }
        cx.notify();
    }

    pub(super) fn set_language(&mut self, pref: LanguagePreference, cx: &mut Context<Self>) {
        self.language_pref = pref;
        i18n::apply_preference(pref);
        self.save_preferences();
        self.search.update(cx, |field, cx| {
            field.set_placeholder(tr("搜索提交说明、哈希…", "Search commits or hashes…"), cx);
        });
        self.repo_filter.update(cx, |field, cx| {
            field.set_placeholder(tr("搜索仓库或子仓…", "Filter repositories…"), cx);
        });
        self.branches_ui.refresh_placeholder(cx);
        self.file_viewer_ui.refresh_placeholders(cx);
        self.refresh_daily_placeholders(cx);
        self.worktrees_ui.refresh_placeholder(cx);
        self.refresh_app_menus(cx);
        cx.notify();
    }

    pub(super) fn open_stash_panel(
        &mut self,
        sub_tab: Option<StashSubTab>,
        cx: &mut Context<Self>,
    ) {
        let next_sub = match sub_tab {
            Some(tab) => tab,
            None => {
                let stash_empty = self
                    .stash_snapshot()
                    .is_some_and(|s| s.entries().is_empty());
                let shelf_empty = self
                    .shelf_snapshot()
                    .is_some_and(|s| s.entries().is_empty());
                match self.stash_sub_tab {
                    StashSubTab::Stash if stash_empty && !shelf_empty => StashSubTab::Shelf,
                    StashSubTab::Shelf if shelf_empty && !stash_empty => StashSubTab::Stash,
                    other => other,
                }
            }
        };
        self.stash_sub_tab = next_sub;
        self.sidebar_visible = true;
        self.dispatch(Action::ShowPanel(Panel::Stash), cx);
        self.refresh_app_menus(cx);
    }

    fn dispatch(&mut self, action: Action, cx: &mut Context<Self>) {
        if let Action::ShowPanel(panel) = &action {
            self.task_workspace_active = matches!(panel, Panel::Commit | Panel::Stash);
            self.compact_history_details = false;
            self.daily_ui.compact_composer_open = false;
        }
        self.workspace.dispatch(action);
        self.sync_history_view(cx);
        self.sync_branches_panel(None, cx);
        self.ensure_branches_loaded_if_visible(cx);
        self.sync_file_viewer(None, cx);
        self.sync_daily_view(cx);
        self.sync_stash_view(cx);
        self.sync_shelf_view(cx);
        self.sync_worktrees_view(cx);
        self.sync_conflict_attention(cx);
        self.preview_first_task_file();
        self.sync_rebase_dialog(cx);
        self.sync_worktree_sync_dialog(cx);
        cx.notify();
    }

    fn sync_conflict_attention(&mut self, cx: &mut Context<Self>) {
        let seq = self.workspace.repo_ops.conflict_attention_seq;
        if seq == self.last_handled_conflict_seq {
            return;
        }
        self.last_handled_conflict_seq = seq;
        if self
            .workspace
            .repo_ops
            .conflict_attention_target
            .as_ref()
            .is_some_and(|target| Some(target) == self.active_worktree())
        {
            self.sidebar_visible = true;
            self.workspace.daily.selection = None;
            self.workspace.daily.diff = None;
            if self.workspace.panel != Panel::Commit {
                self.task_workspace_active = true;
                self.compact_history_details = false;
                self.daily_ui.compact_composer_open = false;
                self.workspace.dispatch(Action::ShowPanel(Panel::Commit));
                self.sync_daily_view(cx);
            }
            self.refresh_app_menus(cx);
        }
    }

    fn preview_first_task_file(&mut self) {
        if !self.task_workspace_active {
            return;
        }
        match self.workspace.panel {
            Panel::Commit => {
                let state = &self.workspace.daily;
                if !state.changes_loading
                    && state.selection.is_none()
                    && let Some(snapshot) = &state.changes
                {
                    use githalo::staging::{ChangeKind, DiffSide};
                    if let Some((side, file)) = snapshot
                        .unstaged
                        .iter()
                        .find(|f| matches!(f.kind, ChangeKind::Conflicted(_)))
                        .map(|f| (DiffSide::Unstaged, f))
                        .or_else(|| {
                            snapshot
                                .staged
                                .iter()
                                .find(|f| matches!(f.kind, ChangeKind::Conflicted(_)))
                                .map(|f| (DiffSide::Staged, f))
                        })
                        .or_else(|| snapshot.unstaged.first().map(|f| (DiffSide::Unstaged, f)))
                        .or_else(|| snapshot.staged.first().map(|f| (DiffSide::Staged, f)))
                    {
                        self.workspace
                            .dispatch(Action::Daily(DailyAction::OpenChange {
                                snapshot: snapshot.clone(),
                                side,
                                path: file.path.clone(),
                            }));
                    }
                }
            }
            Panel::Stash => match self.stash_sub_tab {
                StashSubTab::Stash => {
                    let state = &self.workspace.stashes;
                    if !state.loading
                        && !state.files_loading
                        && state.selected_file.is_none()
                        && state.error.is_none()
                        && let (Some(entry), Some(file)) = (&state.selected, state.files.first())
                    {
                        self.workspace.dispatch(Action::Stash(Box::new(
                            githalo::workspace::StashAction::SelectFile {
                                entry: entry.clone(),
                                file: file.clone(),
                            },
                        )));
                    }
                }
                StashSubTab::Shelf => {
                    let state = &self.workspace.shelves;
                    if !state.loading
                        && !state.diff_loading
                        && state.diff.is_none()
                        && state.error.is_none()
                        && let Some(entry) = &state.selected
                        && let Some(file) =
                            state.selected_file.as_ref().or_else(|| entry.files.first())
                    {
                        self.workspace.dispatch(Action::Shelf(Box::new(
                            githalo::workspace::ShelfAction::SelectFile {
                                entry: entry.clone(),
                                file: file.clone(),
                            },
                        )));
                    }
                }
            },
            _ => {}
        }
    }

    fn sync_history_view(&mut self, cx: &mut Context<Self>) {
        let (selection, job) = self.history_details.update_async(&self.workspace);
        if let Some(patch) = self.history_details.patch_ref() {
            self.schedule_patch_highlight(patch, job, cx);
        }
        if selection.worktree {
            self.log_scroll = UniformListScrollHandle::new();
            self.project_scroll = UniformListScrollHandle::new();
        }
        if selection.commit {
            self.change_scroll = UniformListScrollHandle::new();
            self.commit_refs_expanded = false;
        }
        if selection.file {
            self.diff_scroll = UniformListScrollHandle::new();
            self.commit_diff_block_idx = 0;
        }
        self.apply_pending_fullscreen_scroll(FullscreenDiffSource::Commit);
    }

    fn select_repo(
        &mut self,
        id: WorktreeId,
        group: Option<Option<GroupId>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.selected != Some(id) && self.file_viewer_ui.has_dirty_editors(cx) {
            self.open_confirmation(
                Dialog::UnsavedChanges(PendingDirtyAction::SwitchRepo { id, group }),
                window,
                cx,
            );
            return;
        }
        self.force_select_repo(id, group, window, cx);
    }

    fn force_select_repo(
        &mut self,
        id: WorktreeId,
        group: Option<Option<GroupId>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace.repo(id).is_none() {
            return;
        }
        self.preferred_group = group;
        let previous = self.workspace.selected;
        if previous != Some(id) {
            self.commit_diff_expanded = false;
            self.fullscreen_diff = None;
            self.fullscreen_restore_full_context = None;
            self.fullscreen_pending_line = None;
            self.pending_open_new_branch = false;
            self.pending_open_stash_save = false;
            self.custom_tabs.clear();
            self.search
                .update(cx, |search, cx| search.clear(window, cx));
            self.branches_ui
                .search
                .update(cx, |search, cx| search.clear(window, cx));
            self.file_viewer_ui
                .tree_filter
                .update(cx, |search, cx| search.clear(window, cx));
            self.file_viewer_ui
                .find_input
                .update(cx, |search, cx| search.clear(window, cx));
        }
        self.dispatch(Action::Select(id), cx);
        if previous != Some(id) && self.workspace.selected == Some(id) {
            self.remember_repo_switch(previous, id);
        }
    }

    pub(super) fn select_linked_worktree(
        &mut self,
        path: Option<PathBuf>,
        open_commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same_target = match &path {
            None => self.workspace.active_linked.is_none(),
            Some(p) => {
                let canonical = p.canonicalize().unwrap_or_else(|_| p.clone());
                self.active_worktree().is_some_and(|t| t.root == canonical)
            }
        };
        if same_target {
            if open_commit {
                self.sidebar_visible = true;
                self.dispatch(Action::ShowPanel(Panel::Commit), cx);
                self.refresh_app_menus(cx);
            }
            return;
        }
        if self.file_viewer_ui.has_dirty_editors(cx) {
            self.open_confirmation(
                Dialog::UnsavedChanges(PendingDirtyAction::SwitchLinkedWorktree {
                    path,
                    open_commit,
                }),
                window,
                cx,
            );
            return;
        }
        self.force_select_linked_worktree(path, open_commit, window, cx);
    }

    pub(super) fn force_select_linked_worktree(
        &mut self,
        path: Option<PathBuf>,
        open_commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_diff_expanded = false;
        self.fullscreen_diff = None;
        self.fullscreen_restore_full_context = None;
        self.fullscreen_pending_line = None;
        self.pending_open_new_branch = false;
        self.pending_open_stash_save = false;
        self.custom_tabs.clear();
        self.search
            .update(cx, |search, cx| search.clear(window, cx));
        self.branches_ui
            .search
            .update(cx, |search, cx| search.clear(window, cx));
        self.file_viewer_ui
            .tree_filter
            .update(cx, |search, cx| search.clear(window, cx));
        self.file_viewer_ui
            .find_input
            .update(cx, |search, cx| search.clear(window, cx));
        self.dispatch(Action::SelectLinkedWorktree(path), cx);
        if open_commit {
            self.sidebar_visible = true;
            self.dispatch(Action::ShowPanel(Panel::Commit), cx);
            self.refresh_app_menus(cx);
        }
    }

    pub(super) fn request_quit_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_viewer_ui.has_dirty_editors(cx) {
            self.open_confirmation(
                Dialog::UnsavedChanges(PendingDirtyAction::QuitApp),
                window,
                cx,
            );
            return;
        }
        self.allow_window_close = true;
        self.destroy_popup_menu(cx);
        cx.quit();
    }

    pub(super) fn request_restart_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let needs_guard = matches!(
            &self.app_update,
            updater_ui::AppUpdateState::ReadyToRestart { prepared }
                if prepared.can_in_place_restart()
        );
        if needs_guard && self.file_viewer_ui.has_dirty_editors(cx) {
            self.open_confirmation(
                Dialog::UnsavedChanges(PendingDirtyAction::RestartUpdate),
                window,
                cx,
            );
            return;
        }
        if needs_guard {
            self.allow_window_close = true;
            self.destroy_popup_menu(cx);
        }
        self.install_prepared_update(window, cx);
    }

    fn apply_pending_dirty_action_now(
        &mut self,
        action: PendingDirtyAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PendingDirtyAction::CloseFile(path) => {
                self.force_close_project_file(path, cx);
            }
            PendingDirtyAction::ReloadFile(path) => {
                self.force_reload_project_file(path, cx);
            }
            PendingDirtyAction::SwitchRepo { id, group } => {
                self.force_select_repo(id, group, window, cx);
            }
            PendingDirtyAction::SwitchLinkedWorktree { path, open_commit } => {
                self.force_select_linked_worktree(path, open_commit, window, cx);
            }
            PendingDirtyAction::SyncWorktree { path } => {
                self.force_open_sync_worktree_for(path, window, cx);
            }
            PendingDirtyAction::CloseWindow => {
                self.allow_window_close = true;
                self.destroy_popup_menu(cx);
                window.remove_window();
            }
            PendingDirtyAction::QuitApp => {
                self.allow_window_close = true;
                self.destroy_popup_menu(cx);
                cx.quit();
            }
            PendingDirtyAction::RestartUpdate => {
                self.allow_window_close = true;
                self.destroy_popup_menu(cx);
                self.install_prepared_update(window, cx);
            }
        }
    }

    fn execute_pending_dirty_action(
        &mut self,
        action: PendingDirtyAction,
        save_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlay(window, cx);
        if !save_first {
            self.apply_pending_dirty_action_now(action, window, cx);
            return;
        }
        let saves: Vec<(PathBuf, String)> = match &action {
            PendingDirtyAction::CloseFile(path) | PendingDirtyAction::ReloadFile(path) => self
                .file_viewer_ui
                .collect_dirty_save_for_path(path, cx)
                .into_iter()
                .collect(),
            _ => self.file_viewer_ui.collect_dirty_saves(cx),
        };
        let Some(root) = self.active_worktree().map(|t| t.root.clone()) else {
            self.apply_pending_dirty_action_now(action, window, cx);
            return;
        };
        if saves.is_empty() {
            self.apply_pending_dirty_action_now(action, window, cx);
            return;
        }
        let main_handle = window.window_handle();
        let entity = cx.entity().clone();
        cx.spawn(async move |_this, cx| {
            let result: Result<(), String> = cx
                .background_executor()
                .spawn(async move {
                    for (path, content) in saves {
                        project_files::write_file(&root, &path, &content)?;
                    }
                    Ok(())
                })
                .await;
            let _ = main_handle.update(cx, |_, window, cx| {
                entity.update(cx, |view, cx| match result {
                    Ok(()) => {
                        view.apply_pending_dirty_action_now(action, window, cx);
                    }
                    Err(err) => {
                        view.notice = Some(err.clone());
                        view.open_confirmation(
                            Dialog::ErrorDetail {
                                title: tr("保存文件失败", "Failed to Save File").to_owned(),
                                content: err,
                            },
                            window,
                            cx,
                        );
                    }
                });
            });
        })
        .detach();
    }

    fn unsaved_changes_dialog(&self, action: &PendingDirtyAction, cx: &mut Context<Self>) -> Div {
        let dirty_paths: Vec<PathBuf> = match action {
            PendingDirtyAction::CloseFile(path) | PendingDirtyAction::ReloadFile(path) => {
                vec![path.clone()]
            }
            _ => self.file_viewer_ui.dirty_editor_paths(cx),
        };
        let count = dirty_paths.len().max(1);
        let desc = match action {
            PendingDirtyAction::CloseFile(_) => tr(
                "当前文件有尚未保存的修改。关闭标签页前，是否保存更改？",
                "This file has unsaved changes. Save before closing the tab?",
            )
            .to_owned(),
            PendingDirtyAction::ReloadFile(_) => tr(
                "当前文件有尚未保存的修改。从磁盘重新加载将覆盖编辑器内容，是否先保存或直接放弃？",
                "This file has unsaved changes. Reloading from disk will overwrite your edits.",
            )
            .to_owned(),
            PendingDirtyAction::SwitchRepo { .. }
            | PendingDirtyAction::SwitchLinkedWorktree { .. }
            | PendingDirtyAction::SyncWorktree { .. } => {
                if i18n::is_zh() {
                    format!(
                        "当前仓库有 {count} 个文件包含未保存的修改。切换工作树前，是否先全部保存？"
                    )
                } else {
                    format!(
                        "{count} file(s) in the current worktree have unsaved changes. Save before switching?"
                    )
                }
            }
            PendingDirtyAction::CloseWindow => {
                if i18n::is_zh() {
                    format!("有 {count} 个文件包含未保存的修改。关闭窗口前，是否先全部保存？")
                } else {
                    format!("{count} file(s) have unsaved changes. Save before closing the window?")
                }
            }
            PendingDirtyAction::QuitApp => {
                if i18n::is_zh() {
                    format!("有 {count} 个文件包含未保存的修改。退出应用前，是否先全部保存？")
                } else {
                    format!("{count} file(s) have unsaved changes. Save before quitting GitHalo?")
                }
            }
            PendingDirtyAction::RestartUpdate => {
                if i18n::is_zh() {
                    format!("有 {count} 个文件包含未保存的修改。重启并应用更新前，是否先全部保存？")
                } else {
                    format!(
                        "{count} file(s) have unsaved changes. Save before restarting to apply the update?"
                    )
                }
            }
        };
        let is_reload = matches!(action, PendingDirtyAction::ReloadFile(_));
        let discard_action = action.clone();
        let save_action = action.clone();
        let listed = dirty_paths
            .iter()
            .take(8)
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>();
        let extra = dirty_paths.len().saturating_sub(listed.len());

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(dialog_heading(tr("未保存的更改", "Unsaved Changes")))
            .child(
                div()
                    .text_size(px(12.5))
                    .line_height(px(18.))
                    .text_color(rgb(theme().text))
                    .child(desc),
            )
            .when(!listed.is_empty(), |dlg| {
                dlg.child(
                    div()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .bg(rgb(theme().panel))
                        .px(px(10.))
                        .py(px(7.))
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .font_family(history::mono_font())
                        .text_size(px(11.5))
                        .text_color(rgb(theme().muted))
                        .children(listed.into_iter().map(elide))
                        .when(extra > 0, |box_div| {
                            box_div.child(div().text_color(rgb(theme().subtle)).child(
                                if i18n::is_zh() {
                                    format!("… 以及另外 {extra} 个文件")
                                } else {
                                    format!("… and {extra} more file(s)")
                                },
                            ))
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        text_button("unsaved-cancel", tr("取消", "Cancel"), false).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    )
                    .child(
                        danger_button(
                            "unsaved-discard",
                            if is_reload {
                                tr("放弃更改并重载", "Discard & Reload")
                            } else {
                                tr("放弃更改并继续", "Discard & Continue")
                            },
                            true,
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.execute_pending_dirty_action(
                                    discard_action.clone(),
                                    false,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .when(!is_reload, |row| {
                        row.child(
                            text_button(
                                "unsaved-save-continue",
                                if count > 1 {
                                    tr("全部保存并继续", "Save All & Continue")
                                } else {
                                    tr("保存并继续", "Save & Continue")
                                },
                                true,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.execute_pending_dirty_action(
                                        save_action.clone(),
                                        true,
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                    }),
            )
    }

    pub(super) fn error_detail_dialog(
        &self,
        title: &str,
        content: &str,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let copy_text = content.to_owned();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(dialog_heading(title.to_owned()))
            .child(
                div()
                    .id("error-detail-body")
                    .max_h((viewport_height * 0.5).clamp(px(140.), px(360.)))
                    .overflow_y_scroll()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .bg(rgb(theme().panel))
                    .p(px(10.))
                    .font_family(history::mono_font())
                    .text_size(px(11.5))
                    .line_height(px(17.))
                    .text_color(rgb(theme().text))
                    .child(content.to_owned()),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        text_button("error-detail-copy", tr("复制详情", "Copy Details"), false)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                view.notice =
                                    Some(tr("已复制到剪贴板", "Copied to clipboard").to_owned());
                                cx.notify();
                            })),
                    )
                    .child(
                        text_button("error-detail-close", tr("关闭", "Close"), true).on_click(
                            cx.listener(|view, _, window, cx| view.close_overlay(window, cx)),
                        ),
                    ),
            )
    }

    fn sync_pending_dialogs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_open_new_branch && !self.workspace.daily.branches_loading {
            self.pending_open_new_branch = false;
            if self.overlay.is_none()
                && let Some(snapshot) = self.active_branch_snapshot()
            {
                self.open_branch_form(snapshot, window, cx);
            }
        }
        if self.pending_open_stash_save && !self.workspace.stashes.loading {
            self.pending_open_stash_save = false;
            if self.overlay.is_none() && self.stash_snapshot().is_some() {
                self.open_stash_save(window, cx);
            }
        }
    }

    fn toggle_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        if self.sidebar_visible && rail_panel(self.workspace.panel) == panel {
            self.sidebar_visible = false;
            self.refresh_app_menus(cx);
            cx.notify();
        } else {
            self.sidebar_visible = true;
            let target = if rail_panel(self.workspace.panel) == panel {
                self.workspace.panel
            } else {
                panel
            };
            self.dispatch(Action::ShowPanel(target), cx);
            self.refresh_app_menus(cx);
        }
    }

    fn titlebar(&self, cx: &mut Context<Self>) -> Div {
        let selected = self
            .workspace
            .selected
            .and_then(|id| self.workspace.repo(id));
        let active_linked = self
            .workspace
            .active_linked
            .as_ref()
            .filter(|w| Some(w.owner_id) == self.workspace.selected);
        let title = selected.map_or(tr("选择仓库", "Select Repository"), |repo| {
            repo.name.as_str()
        });
        let has_nested = selected.is_some_and(|repo| {
            self.workspace
                .nested
                .get(&repo.target.id)
                .is_some_and(|n| !n.children.is_empty())
        });
        let writable = self.daily_can_write();
        let active_branch = self.workspace.active_branch();
        let branch = selected.map(|_| {
            let current = active_branch.unwrap_or("—");
            div()
                .id("current-branch")
                .role(Role::Button)
                .aria_label(format!(
                    "{} {current}",
                    tr("本地分支，当前", "Local branch:")
                ))
                .aria_expanded(matches!(
                    self.overlay,
                    Some(Overlay::Menu {
                        kind: MenuKind::Branches,
                        ..
                    })
                ))
                .flex()
                .items_center()
                .gap(px(5.))
                .min_w_0()
                .h(rems(1.75))
                .px(px(8.))
                .max_w(px(280.))
                .rounded(px(6.))
                .child(icon(Icon::Branch, theme().brand))
                .child(elide(current).font_weight(FontWeight::MEDIUM))
                .child(icon(Icon::ChevronDown, theme().subtle))
                .when(writable, |button| {
                    button
                        .tab_index(0)
                        .hover(|button| button.bg(rgb(theme().hover)))
                        .focus_visible(|button| button.bg(rgb(theme().hover)))
                        .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
                            view.open_branches(event.position(), window, cx);
                        }))
                })
        });

        let action_group: Option<AnyElement> = selected.map(|repo| {
            let repo_id = repo.target.id;
            let fetching = repo.fetching;
            let (raw_counts, sync_issue, historical) = self
                .workspace
                .active_sync_counts()
                .unwrap_or((None, None, false));
            let sync_counts = raw_counts.filter(|_| sync_issue.is_none() || historical);
            let behind = sync_counts.map_or(0, |counts| counts.behind);
            let ahead = sync_counts.map_or(0, |counts| counts.ahead);
            let historical = repo.historical;

            let pull_badge = format_sync_badge_count(behind).map(|text| {
                let (bg, border, fg) = if !writable {
                    (theme().hover, theme().border, theme().subtle)
                } else if historical {
                    (theme().warn_bg, theme().warn_border, theme().warning)
                } else {
                    (theme().accent_bg, theme().accent_border, theme().link)
                };
                (text, bg, border, fg)
            });
            let push_badge = format_sync_badge_count(ahead).map(|text| {
                let (bg, border, fg) = if !writable {
                    (theme().hover, theme().border, theme().subtle)
                } else if historical {
                    (theme().warn_bg, theme().warn_border, theme().warning)
                } else {
                    (theme().success_bg, theme().success_border, theme().success)
                };
                (text, bg, border, fg)
            });

            let active_write = self.workspace.active_write(repo_id);
            let pulling =
                active_write.is_some_and(|w| w.kind == githalo::workspace::WriteKind::Pull);
            let pushing =
                active_write.is_some_and(|w| w.kind == githalo::workspace::WriteKind::Push);

            let pull_label: String = if pulling {
                match active_write.and_then(|w| w.percent) {
                    Some(p) if i18n::is_zh() => format!("拉取 {p}%"),
                    Some(p) => format!("Pull {p}%"),
                    None => tr("拉取中…", "Pulling…").to_owned(),
                }
            } else {
                tr("拉取", "Pull").to_owned()
            };
            let push_label: String = if pushing {
                match active_write.and_then(|w| w.percent) {
                    Some(p) if i18n::is_zh() => format!("推送 {p}%"),
                    Some(p) => format!("Push {p}%"),
                    None => tr("推送中…", "Pushing…").to_owned(),
                }
            } else {
                tr("推送", "Push").to_owned()
            };

            let pull_tip = format_remote_action_tip(
                RemoteOperation::Pull,
                active_branch,
                active_write.filter(|_| pulling),
                behind,
                sync_counts.is_some(),
                historical,
            );

            let push_tip = format_remote_action_tip(
                RemoteOperation::Push,
                active_branch,
                active_write.filter(|_| pushing),
                ahead,
                sync_counts.is_some(),
                historical,
            );

            let pull_icon_tint = if pulling {
                Some(theme().link)
            } else if behind > 0 {
                Some(if historical {
                    theme().warning
                } else {
                    theme().link
                })
            } else {
                None
            };
            let push_icon_tint = if pushing {
                Some(theme().success)
            } else if ahead > 0 {
                Some(if historical {
                    theme().warning
                } else {
                    theme().success
                })
            } else {
                None
            };

            let seg = |id: &'static str,
                       ico: Icon,
                       label: String,
                       tip: String,
                       enabled: bool,
                       active_bg: Option<u32>,
                       text_tint: Option<u32>,
                       icon_tint: Option<u32>,
                       badge: Option<(String, u32, u32, u32)>| {
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(tip.clone())
                    .tooltip(tooltip(tip))
                    .h_full()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .when_some(active_bg, |b, bg| b.bg(rgb(bg)))
                    .text_size(rems(0.76))
                    .when(active_bg.is_some(), |b| b.font_weight(FontWeight::MEDIUM))
                    .text_color(rgb(if let Some(c) = text_tint {
                        c
                    } else if !enabled {
                        theme().subtle
                    } else {
                        theme().text
                    }))
                    .child(icon(
                        ico,
                        if let Some(c) = icon_tint.or(text_tint) {
                            c
                        } else if !enabled {
                            theme().subtle
                        } else {
                            theme().muted
                        },
                    ))
                    .child(label)
                    .children(badge.map(|(text, bg, border, fg)| {
                        div()
                            .flex_shrink_0()
                            .px(px(5.))
                            .py(px(0.5))
                            .rounded(px(999.))
                            .bg(rgb(bg))
                            .border_1()
                            .border_color(rgb(border))
                            .text_size(rems(0.66))
                            .line_height(rems(0.92))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(fg))
                            .child(text)
                    }))
                    .when(enabled, |b| {
                        b.tab_index(0).hover(|s| s.bg(rgb(theme().hover)))
                    })
            };
            div()
                .flex_shrink_0()
                .h(rems(1.6875))
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(theme().border_strong))
                .bg(rgb(theme().card))
                .overflow_hidden()
                .flex()
                .items_center()
                .child(
                    seg(
                        "refresh-current",
                        Icon::Refresh,
                        if fetching {
                            tr("获取中…", "Fetching…").to_owned()
                        } else {
                            tr("获取", "Fetch").to_owned()
                        },
                        tr(
                            concat!("获取远端更新 (", primary_key!(shift), "T)"),
                            concat!("Fetch Remote Updates (", primary_key!(shift), "T)"),
                        )
                        .to_owned(),
                        !fetching,
                        fetching.then_some(theme().brand_bg),
                        fetching.then_some(theme().brand_text),
                        None,
                        None,
                    )
                    .when(!fetching, |b| {
                        b.on_click(cx.listener(move |view, _, _, cx| {
                            view.dispatch(Action::FetchRepo(repo_id), cx);
                        }))
                    }),
                )
                .child(div().w(px(1.)).h_full().bg(rgb(theme().border_strong)))
                .child(
                    seg(
                        "pull-current",
                        Icon::Download,
                        pull_label,
                        pull_tip,
                        writable,
                        pulling.then_some(theme().accent_bg),
                        pulling.then_some(theme().link),
                        pull_icon_tint,
                        if pulling { None } else { pull_badge },
                    )
                    .when(writable, |b| {
                        b.on_click(cx.listener(|view, _, window, cx| {
                            view.prepare_remote(RemoteOperation::Pull, window, cx);
                        }))
                    }),
                )
                .child(div().w(px(1.)).h_full().bg(rgb(theme().border_strong)))
                .child(
                    seg(
                        "push-current",
                        Icon::Upload,
                        push_label,
                        push_tip,
                        writable,
                        pushing.then_some(theme().success_bg),
                        pushing.then_some(theme().success),
                        push_icon_tint,
                        if pushing { None } else { push_badge },
                    )
                    .when(writable, |b| {
                        b.on_click(cx.listener(|view, _, window, cx| {
                            view.prepare_remote(RemoteOperation::Push, window, cx);
                        }))
                    }),
                )
                .into_any_element()
        });

        let repo_picker_open = self.toolbar_picker_open(PickerKind::Repositories);
        let more_open = self.toolbar_picker_open(PickerKind::Actions);

        div()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    if matches!(view.overlay, Some(Overlay::Toolbar(_))) {
                        view.close_overlay(window, cx);
                    }
                }),
            )
            .h(rems(toolbar::TITLEBAR_HEIGHT))
            .flex_shrink_0()
            .pl(px(toolbar::TITLEBAR_LEFT))
            .pr(px(toolbar::TITLEBAR_RIGHT))
            .flex()
            .items_center()
            .gap(px(7.))
            .bg(rgb(theme().chrome))
            .when(
                self.workspace.ready && self.workspace.repos.is_empty(),
                |r| {
                    r.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(app_mark(21.))
                            .child("GitHalo"),
                    )
                },
            )
            .when(
                !self.workspace.ready || !self.workspace.repos.is_empty(),
                |r| {
                    r.child(
                        div()
                            .id("worktree-picker")
                            .role(Role::Button)
                            .aria_expanded(repo_picker_open)
                            .aria_label(format!("{} {title}", tr("选择仓库，当前", "Repository:")))
                            .tab_index(0)
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(rems(1.75))
                            .px(px(8.))
                            .min_w(px(96.))
                            .max_w(px(260.))
                            .rounded(px(6.))
                            .hover(|s| s.bg(rgb(theme().hover)))
                            .focus_visible(|s| s.bg(rgb(theme().hover)))
                            .child(icon(
                                if has_nested {
                                    Icon::Stack
                                } else {
                                    Icon::RepoBook
                                },
                                theme().muted,
                            ))
                            .when(repo_picker_open, |b| b.bg(rgb(theme().hover)))
                            .child(elide(title).font_weight(FontWeight::MEDIUM))
                            .child(icon(
                                if repo_picker_open {
                                    Icon::ChevronUp
                                } else {
                                    Icon::ChevronDown
                                },
                                theme().subtle,
                            ))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.toggle_toolbar_picker(PickerKind::Repositories, window, cx);
                            })),
                    )
                },
            )
            .when_some(active_linked, |row, linked| {
                let linked_path = abbreviate_home_path(&linked.target.root.to_string_lossy());
                row.child(
                    div()
                        .id("active-linked-wt-pill")
                        .h(rems(1.55))
                        .px(px(7.))
                        .rounded(px(5.))
                        .bg(rgb(theme().brand_bg))
                        .border_1()
                        .border_color(rgb(theme().brand_border))
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .max_w(px(210.))
                        .child(icon(Icon::Branch, theme().brand_text))
                        .child(
                            div()
                                .id("active-linked-wt-open")
                                .min_w_0()
                                .cursor_pointer()
                                .text_size(rems(0.73))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(theme().brand_text))
                                .tooltip(tooltip(linked_path))
                                .child(elide(format!("WT · {}", linked.name)))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.sidebar_visible = true;
                                    view.dispatch(Action::ShowPanel(Panel::Worktrees), cx);
                                    view.refresh_app_menus(cx);
                                })),
                        )
                        .child(
                            icon_button(
                                "exit-linked-wt",
                                Icon::Close,
                                tr("回到主工作树", "Return to main repository"),
                            )
                            .size(px(16.))
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.select_linked_worktree(None, false, window, cx);
                                },
                            )),
                        ),
                )
            })
            .children(selected.map(|_| vertical_rule()))
            .children(branch)
            .child(div().flex_1().h_full().min_w(px(24.)).on_mouse_down(
                MouseButton::Left,
                |event, window, _| {
                    if cfg!(target_os = "macos") {
                        if event.click_count == 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    }
                },
            ))
            .children(action_group)
            .child(
                icon_button("more-actions", Icon::More, toolbar::more_actions_tooltip())
                    .aria_expanded(more_open)
                    .relative()
                    .when(self.has_update_notice(), |button| {
                        button
                            .aria_description(tr(
                                "菜单中有软件更新",
                                "Software update in More Actions",
                            ))
                            .child(
                                div()
                                    .absolute()
                                    .top(px(3.))
                                    .right(px(3.))
                                    .size(px(5.))
                                    .rounded_full()
                                    .bg(rgb(theme().brand)),
                            )
                    })
                    .when(more_open, |b| b.bg(rgb(theme().hover)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_toolbar_picker(PickerKind::Actions, window, cx);
                    })),
            )
    }

    fn first_workspace(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        div()
            .id("welcome-workspace")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(rems(1.0))
            .bg(rgb(theme().panel))
            .p(rems(1.5))
            .drag_over::<gpui::ExternalPaths>(|s, _, _, _| s.bg(rgb(theme().brand_bg)))
            .on_drop::<gpui::ExternalPaths>(cx.listener(|v, paths: &gpui::ExternalPaths, _, cx| {
                v.drop_external_paths(paths, None, cx)
            }))
            .child(app_mark(76.))
            .child(
                div()
                    .text_size(rems(1.75))
                    .line_height(rems(2.2))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("打开你的第一个仓库", "Open your first repository")),
            )
            .child(div().text_color(rgb(theme().muted)).child(tr(
                "将本地仓库文件夹拖到窗口，或选择一种方式开始。",
                "Drop a local repository folder here, or choose how to get started.",
            )))
            .child(
                div()
                    .mt(px(4.))
                    .flex()
                    .gap(px(10.))
                    .child(
                        icon_text_button(
                            "welcome-add",
                            Icon::Folder,
                            tr("添加本地仓库…", "Add local repository…"),
                            true,
                            true,
                        )
                        .h(rems(2.2))
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.select_path(overlay::PathOperation::Add(None), w, cx)
                        })),
                    )
                    .child(
                        icon_text_button(
                            "welcome-clone",
                            Icon::Download,
                            tr("克隆仓库…", "Clone repository…"),
                            false,
                            true,
                        )
                        .h(rems(2.2))
                        .on_click(cx.listener(|v, _, w, cx| v.open_clone_dialog(None, w, cx))),
                    ),
            )
            .child(
                div()
                    .id("welcome-init")
                    .role(Role::Button)
                    .aria_label(tr("初始化新仓库", "Initialize repository"))
                    .tab_index(0)
                    .px(px(8.))
                    .py(px(4.))
                    .text_color(rgb(theme().brand_text))
                    .rounded(px(4.))
                    .hover(|b| b.bg(rgb(theme().brand_bg)))
                    .focus_visible(|b| b.bg(rgb(theme().brand_bg)))
                    .child(tr("初始化新仓库…", "Initialize a new repository…"))
                    .on_click(cx.listener(|v, _, w, cx| v.open_init_dialog(None, w, cx))),
            )
    }

    fn main_content_width(&self, viewport: Pixels) -> Pixels {
        viewport
            - px(38. * self.ui_scale as f32 / 100.)
            - if self.sidebar_visible {
                self.sidebar_width_for(viewport) + px(4.)
            } else {
                px(0.)
            }
    }

    fn rail(&self, cx: &mut Context<Self>) -> Div {
        let counts = self.sidebar_badge_counts();
        let repo_dot_color = if !self.sidebar_visible || self.workspace.panel == Panel::ProjectFiles
        {
            if counts.commit_conflicts {
                Some(theme().error)
            } else if counts.commit_files > 0 {
                Some(theme().link)
            } else if counts.actionable_repos > 0 {
                Some(theme().brand)
            } else {
                None
            }
        } else {
            None
        };
        let button = |id: &'static str,
                      panel: Panel,
                      ico: Icon,
                      label: &'static str,
                      dot_color: Option<u32>| {
            let active = self.sidebar_visible && rail_panel(self.workspace.panel) == panel;
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .aria_expanded(active)
                .tab_index(0)
                .tooltip(tooltip(label.to_owned()))
                .relative()
                .size(rems(1.75))
                .rounded(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .when(active, |b| b.bg(rgb(theme().brand_bg)))
                .hover(move |s| {
                    s.bg(rgb(if active {
                        theme().brand_bg
                    } else {
                        theme().hover
                    }))
                })
                .child(icon(
                    ico,
                    if active {
                        theme().brand_text
                    } else {
                        theme().subtle
                    },
                ))
                .when_some(dot_color, |btn, color| {
                    btn.child(
                        div()
                            .absolute()
                            .top(px(2.))
                            .right(px(2.))
                            .size(px(6.5))
                            .rounded(px(999.))
                            .bg(rgb(color))
                            .border_1()
                            .border_color(rgb(theme().rail_bg)),
                    )
                })
                .on_click(cx.listener(move |view, _, _, cx| view.toggle_panel(panel, cx)))
        };
        div()
            .w(rems(2.375))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(8.))
            .gap(px(6.))
            .bg(rgb(theme().rail_bg))
            .border_r_1()
            .border_color(rgb(theme().border))
            .child(button(
                "repo-tool",
                Panel::Repositories,
                Icon::Repositories,
                tr(
                    concat!("仓库与版本控制 (", primary_key!(), "1)"),
                    concat!("Repositories & Git (", primary_key!(), "1)"),
                ),
                repo_dot_color,
            ))
            .child(button(
                "project-tool",
                Panel::ProjectFiles,
                Icon::Folder,
                tr(
                    concat!("项目文件与代码编辑器 (", primary_key!(), "2)"),
                    concat!("Project Files & Editor (", primary_key!(), "2)"),
                ),
                None,
            ))
    }

    fn sidebar_width_for(&self, viewport: Pixels) -> Pixels {
        let scale = self.ui_scale as f32 / 100.;
        let min_w = px(216. * scale);
        let default_min = px(286. * scale);
        let default_max = px(352. * scale);
        let max = (viewport * 0.36).clamp(min_w, px(400. * scale));
        self.sidebar_width
            .unwrap_or_else(|| (viewport * 0.225).clamp(default_min, default_max))
            .clamp(min_w, max)
    }

    fn sash(&self, width: Pixels, cx: &mut Context<Self>) -> Div {
        div()
            .w(px(4.))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(rgb(theme().border))
            .bg(rgb(theme().panel))
            .cursor(CursorStyle::ResizeLeftRight)
            .hover(|s| s.bg(rgb(theme().brand)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                    view.sidebar_drag = Some((event.position.x, width));
                    cx.stop_propagation();
                }),
            )
    }

    fn remote_progress_banner(&self) -> Option<gpui::AnyElement> {
        let id = self.workspace.selected?;
        let active = self.workspace.active_write(id)?;
        if !matches!(
            active.kind,
            githalo::workspace::WriteKind::Pull | githalo::workspace::WriteKind::Push
        ) {
            return None;
        }
        let is_pull = active.kind == githalo::workspace::WriteKind::Pull;
        let (bg, border, accent, track_bg, ico) = if is_pull {
            (
                theme().accent_bg,
                theme().accent_border,
                theme().link,
                theme().card,
                Icon::Download,
            )
        } else {
            (
                theme().success_bg,
                theme().success_border,
                theme().success,
                theme().card,
                Icon::Upload,
            )
        };
        let detail = active.progress.as_deref().unwrap_or_else(|| {
            if is_pull {
                tr("正在连接远端并拉取数据…", "Connecting to remote…")
            } else {
                tr("正在连接远端并推送提交…", "Connecting to remote…")
            }
        });
        let pct = active.percent;

        Some(
            div()
                .id("remote-progress-banner")
                .h(rems(1.75))
                .flex_shrink_0()
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(8.))
                .bg(rgb(bg))
                .border_t_1()
                .border_color(rgb(border))
                .text_size(rems(0.74))
                .child(div().size(px(6.5)).rounded(px(999.)).bg(rgb(accent)))
                .child(icon(ico, accent))
                .child(
                    div()
                        .flex_shrink_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(accent))
                        .child(active.label.clone()),
                )
                .child(
                    div()
                        .text_color(rgb(theme().muted))
                        .min_w_0()
                        .flex_1()
                        .child(elide(detail.to_owned())),
                )
                .child(if let Some(p) = pct {
                    let fill_w = (f32::from(p.min(100)) / 100.0) * 132.0;
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(
                            div()
                                .w(px(132.))
                                .h(px(5.))
                                .rounded(px(999.))
                                .bg(rgb(track_bg))
                                .border_1()
                                .border_color(rgb(border))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .w(px(fill_w.max(4.)))
                                        .h_full()
                                        .rounded(px(999.))
                                        .bg(rgb(accent)),
                                ),
                        )
                        .child(
                            div()
                                .w(px(32.))
                                .text_align(gpui::TextAlign::Right)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(accent))
                                .child(format!("{p}%")),
                        )
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .px(px(7.))
                        .py(px(1.))
                        .rounded(px(999.))
                        .bg(rgb(track_bg))
                        .border_1()
                        .border_color(rgb(border))
                        .text_size(rems(0.68))
                        .text_color(rgb(accent))
                        .child(tr("进行中…", "In progress…"))
                        .into_any_element()
                })
                .into_any_element(),
        )
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.workspace.daily;
        let active_write = self
            .workspace
            .selected
            .and_then(|id| self.workspace.active_write(id));
        let running = active_write.is_some();
        let active_msg = active_write.map(|active| match active.progress.as_deref() {
            Some(detail) => format!("{} · {detail}", active.label),
            None => active.label.clone(),
        });
        let active_color = active_write.map_or(theme().brand_text, |active| match active.kind {
            githalo::workspace::WriteKind::Pull => theme().link,
            githalo::workspace::WriteKind::Push => theme().success,
            _ => theme().brand_text,
        });
        let message: Option<(String, u32, bool, bool)> = if let Some(text) = active_msg {
            Some((text, active_color, false, false))
        } else if let Some(error) = &state.error {
            Some((error.clone(), theme().error, true, true))
        } else if let Some(notice) = &self.notice {
            Some((notice.clone(), theme().warning, true, false))
        } else if let Some(notice) = &state.notice {
            Some((notice.clone(), theme().muted, true, false))
        } else {
            self.workspace
                .message
                .clone()
                .map(|message| (message, theme().warning, true, false))
        };

        div()
            .h(rems(1.625))
            .flex_shrink_0()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .border_t_1()
            .border_color(rgb(theme().border))
            .bg(rgb(theme().chrome))
            .text_size(rems(0.72))
            .text_color(rgb(theme().subtle))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(div().size(px(6.)).rounded(px(999.)).bg(rgb(if running {
                        active_color
                    } else {
                        theme().brand
                    })))
                    .child(if let Some(active) = active_write {
                        match active.kind {
                            githalo::workspace::WriteKind::Pull => tr("拉取中", "Pulling"),
                            githalo::workspace::WriteKind::Push => tr("推送中", "Pushing"),
                            githalo::workspace::WriteKind::Commit => tr("提交中", "Committing"),
                            githalo::workspace::WriteKind::Other => tr("运行中", "Busy"),
                        }
                    } else {
                        tr("就绪", "Ready")
                    }),
            )
            .child(self.hovered_hint_bar.clone())
            .children(message.map(|(message, color, dismissible, is_error)| {
                let first_line = message.lines().next().unwrap_or_default().to_owned();
                let detail_msg = message.clone();
                let detail_title = if is_error {
                    tr("错误详情", "Error Details").to_owned()
                } else {
                    tr("状态消息详情", "Message Details").to_owned()
                };
                div()
                    .min_w_0()
                    .max_w(px(620.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_color(rgb(color))
                    .child(
                        div()
                            .id("workspace-message")
                            .role(Role::Status)
                            .aria_label(message.clone())
                            .min_w_0()
                            .flex_1()
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .tooltip(tooltip(if i18n::is_zh() {
                                format!("{message}\n（点击查看完整详情与复制）")
                            } else {
                                format!("{message}\n(Click to view full details & copy)")
                            }))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.open_confirmation(
                                    Dialog::ErrorDetail {
                                        title: detail_title.clone(),
                                        content: detail_msg.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            }))
                            .child(elide(first_line)),
                    )
                    .when(dismissible, |bar| {
                        bar.child(
                            icon_button("clear-message", Icon::Close, tr("关闭消息", "Dismiss"))
                                .size(px(18.))
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.notice = None;
                                    view.dispatch(Action::ClearMessage, cx);
                                })),
                        )
                    })
            }))
            .children(self.render_status_bar_update_pill(cx))
    }
}

fn home_prefix() -> Option<&'static str> {
    static HOME_PREFIX: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME_PREFIX
        .get_or_init(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| h.trim_end_matches('/').to_owned())
                .filter(|h| !h.is_empty())
        })
        .as_deref()
}

pub(super) fn abbreviate_home_path(raw: &str) -> String {
    let path = githalo::platform::display_path(std::path::Path::new(raw));
    let raw = path.to_string_lossy();
    let raw = raw.as_ref();
    if let Some(home) = home_prefix()
        && let Some(rest) = raw.strip_prefix(home)
    {
        if rest.is_empty() {
            return "~".to_owned();
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    raw.to_owned()
}

/// Queue of folders the app was asked to open (command-line arguments and macOS "open" events).
fn open_request_channel() -> &'static (
    async_channel::Sender<PathBuf>,
    async_channel::Receiver<PathBuf>,
) {
    static CHANNEL: OnceLock<(
        async_channel::Sender<PathBuf>,
        async_channel::Receiver<PathBuf>,
    )> = OnceLock::new();
    CHANNEL.get_or_init(async_channel::unbounded)
}

/// Asks the window to add (if needed) and select the repository containing `path`.
pub fn request_open_path(path: PathBuf) {
    let _ = open_request_channel().0.try_send(path);
}

/// Converts a `file://` URL from the platform into a local path.
pub fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    (!decoded.is_empty()).then(|| PathBuf::from(decoded))
}

impl DesktopView {
    fn find_repo_by_root(&self, root: &std::path::Path) -> Option<WorktreeId> {
        self.workspace
            .repos
            .iter()
            .find(|repo| repo.target.root == root)
            .map(|repo| repo.target.id)
    }

    /// Adds the repository containing `path` if it is not registered yet, then selects it.
    fn open_external_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        match githalo::git::discover(&path) {
            Ok(root) => {
                if self.find_repo_by_root(&root).is_none() {
                    self.dispatch(
                        Action::AddRepos {
                            paths: vec![root.clone()],
                            group: None,
                        },
                        cx,
                    );
                }
                self.pending_open_root = Some(root);
            }
            // Not a repository: let the normal add flow scan it as a folder or report the error.
            Err(_) => self.dispatch(
                Action::AddRepos {
                    paths: vec![path],
                    group: None,
                },
                cx,
            ),
        }
        cx.notify();
    }

    fn sync_pending_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = &self.pending_open_root else {
            return;
        };
        let Some(id) = self.find_repo_by_root(root) else {
            return;
        };
        self.pending_open_root = None;
        cx.defer_in(window, move |view, window, cx| {
            view.select_repo(id, None, window, cx);
            window.activate_window();
        });
    }
}

impl Render for DesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_pending_open(window, cx);
        self.sync_sidebar_board_cache(cx);
        self.sync_container_discovery_dialog(window, cx);
        self.sync_pending_dialogs(window, cx);
        self.ensure_project_file_editors(window, cx);
        self.ensure_custom_tab_editors(cx);
        self.ensure_branches_loaded_if_visible(cx);
        let fallback_path = self
            .active_worktree()
            .map(|target| abbreviate_home_path(&target.root.to_string_lossy()));
        self.hovered_hint_bar
            .update(cx, |bar, cx| bar.set_fallback(fallback_path, cx));
        let viewport = window.viewport_size().width;
        let viewport_height = window.viewport_size().height;
        let sidebar_width = self.sidebar_width_for(viewport);
        let available = self.main_content_width(viewport);
        let root = div()
            .id("main-window")
            .key_context("GitClient")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(theme().chrome))
            .text_color(rgb(theme().text))
            .text_size(rems(0.8125))
            .line_height(rems(1.22))
            .when(self.ui_font_weight != 400, |root| {
                root.font_weight(gpui::FontWeight(self.ui_font_weight as f32))
            })
            .when(!self.ui_font.is_empty(), |root| {
                root.font_family(gpui::SharedString::from(self.ui_font.clone()))
            })
            .on_action(cx.listener(|view, _: &Dismiss, window, cx| {
                if view.popup_menu_visible {
                    view.close_popup_menu(cx);
                    view.focus.focus(window, cx);
                } else if view.overlay.is_some() {
                    if !view.cancel_admin_removal(cx) {
                        view.close_overlay(window, cx);
                    }
                } else if view.fullscreen_diff.is_some() {
                    view.exit_fullscreen_diff(window, cx);
                } else if view.compact_history_details
                    && !view.task_workspace_active
                    && view.workspace.active_project_file.is_none()
                    && !view.commit_diff_expanded
                    && view.custom_tabs.active_id.is_none()
                    && view.main_content_width(window.viewport_size().width)
                        < px(680. * view.ui_scale as f32 / 100.)
                {
                    view.compact_history_details = false;
                    cx.notify();
                } else if view.dismiss_editor_bars(window, cx) {
                    // Closed find/replace or go-to-line bar inside the active code editor.
                } else if let Some(active_id) = view.custom_tabs.active_id {
                    view.custom_tabs.close(active_id);
                    cx.notify();
                } else if view.working_patch_open()
                    && view.daily_ui.compact_composer_open
                    && window.viewport_size().height < px(600. * view.ui_scale as f32 / 100.)
                {
                    view.daily_ui.compact_composer_open = false;
                    view.focus.focus(window, cx);
                    cx.notify();
                } else if view.working_patch_open() {
                    view.task_workspace_active = false;
                    view.dispatch_daily(DailyAction::CloseChange, cx);
                } else if view.stash_patch_open() {
                    view.close_stash_patch(cx);
                } else if view.shelf_patch_open() {
                    view.close_shelf_patch(cx);
                } else if view.commit_diff_expanded && view.workspace.selected_file.is_some() {
                    view.commit_diff_expanded = false;
                    cx.notify();
                } else if !view.search.read(cx).text().is_empty() {
                    view.search
                        .update(cx, |search, cx| search.clear(window, cx));
                } else if view.workspace.selected_file.is_some() {
                    view.close_diff(cx);
                } else if view.workspace.selected_commits.len() > 1
                    && let Some(primary) = view
                        .workspace
                        .selected_commit
                        .clone()
                        .or_else(|| view.workspace.selected_commits.first().cloned())
                {
                    view.dispatch(Action::SelectCommit(primary), cx);
                }
            }))
            .on_action(cx.listener(|view, _: &FocusNext, window, cx| {
                view.advance_focus(false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &FocusPrevious, window, cx| {
                view.advance_focus(true, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ShowSelectedDiff, _, cx| {
                if view.overlay.is_none() {
                    view.trigger_selected_change_show_diff(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &EditSelectedSource, window, cx| {
                if view.overlay.is_none() {
                    view.trigger_selected_change_edit_source(window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &DiffCopy, window, cx| {
                if view.overlay.is_none() && view.focus.is_focused(window) {
                    view.try_copy_diff_selection(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &DiffSelectAll, window, cx| {
                if view.overlay.is_none() && view.focus.is_focused(window) {
                    view.try_select_all_diff(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &OpenCommandPalette, window, cx| {
                view.open_toolbar_picker(PickerKind::Actions, window, cx);
            }))
            .on_action(cx.listener(|view, _: &OpenCommit, window, cx| {
                if view.overlay.is_none() {
                    view.sidebar_visible = true;
                    view.dispatch(Action::ShowPanel(Panel::Commit), cx);
                    view.focus_commit_message(window, cx);
                    view.refresh_app_menus(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &Quit, window, cx| {
                view.request_quit_app(window, cx);
            }))
            .on_action(cx.listener(|view, _: &TriggerPull, window, cx| {
                if view.overlay.is_none() {
                    view.prepare_remote(RemoteOperation::Pull, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &TriggerPush, window, cx| {
                if view.overlay.is_none() {
                    view.prepare_remote(RemoteOperation::Push, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &FocusSearch, window, cx| {
                if view.overlay.is_none() {
                    view.search.focus_handle(cx).focus(window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &ToggleBranches, _, cx| {
                if view.overlay.is_none() {
                    view.toggle_branches_panel(cx);
                    view.refresh_app_menus(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &SaveFile, _, cx| {
                if view.overlay.is_none() {
                    view.save_active_project_file(cx);
                }
            }))
            .on_action(cx.listener(|view, _: &ToggleMarkdownPreview, window, cx| {
                if view.overlay.is_none() {
                    view.toggle_markdown_preview(window, cx);
                }
            }));
        let root = self
            .attach_menu_actions(root, cx)
            .on_mouse_move(
                cx.listener(|view, event: &gpui::MouseMoveEvent, window, cx| {
                    if let Some((origin, width)) = view.sidebar_drag {
                        view.sidebar_width = Some(width + event.position.x - origin);
                        cx.notify();
                    } else if let Some((origin, width)) = view.branches_ui.drag {
                        view.branches_ui.width = Some(width + event.position.x - origin);
                        cx.notify();
                    } else if let Some((origin_y, start_h)) = view.branches_drawer_drag {
                        let next =
                            (start_h + origin_y - event.position.y).clamp(px(140.), px(460.));
                        view.branches_drawer_height = next;
                        cx.notify();
                    } else if let Some((origin_y, start_h)) = view.daily_ui.draft_drag {
                        let next = (start_h + origin_y - event.position.y).clamp(px(64.), px(260.));
                        view.daily_ui.draft_height = next;
                        view.sync_commit_draft_height(cx);
                        cx.notify();
                    } else if let Some((origin_y, start_h)) = view.multi_commit_details_drag {
                        let next =
                            (start_h + origin_y - event.position.y).clamp(px(120.), px(520.));
                        view.multi_commit_details_height = next;
                        cx.notify();
                    } else if let Some((origin_y, start_h)) = view.commit_details_bottom_drag {
                        let max_h =
                            (window.viewport_size().height - px(220.)).clamp(px(200.), px(640.));
                        let next = (start_h + origin_y - event.position.y).clamp(px(180.), max_h);
                        view.commit_details_bottom_height = next;
                        cx.notify();
                    } else if let Some((origin, start_w)) = view.file_viewer_ui.markdown_split_drag
                    {
                        let viewport = window.viewport_size().width;
                        let sidebar_w = if view.sidebar_visible {
                            view.sidebar_width_for(viewport) + px(4.)
                        } else {
                            px(0.)
                        };
                        let scale = view.ui_scale as f32 / 100.;
                        let max_w =
                            (viewport - px(38. * scale) - sidebar_w - px(240.)).max(px(220.));
                        view.file_viewer_ui.markdown_editor_width =
                            Some((start_w + event.position.x - origin).clamp(px(220.), max_w));
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| {
                    if view.popup_menu_visible {
                        view.close_popup_menu(cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _, _, _| {
                    view.sidebar_drag = None;
                    view.branches_ui.drag = None;
                    view.branches_drawer_drag = None;
                    view.daily_ui.draft_drag = None;
                    view.multi_commit_details_drag = None;
                    if view.commit_details_bottom_drag.take().is_some() {
                        view.save_preferences();
                    }
                    view.file_viewer_ui.markdown_split_drag = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _, _, _| {
                    view.sidebar_drag = None;
                    view.branches_ui.drag = None;
                    view.branches_drawer_drag = None;
                    view.daily_ui.draft_drag = None;
                    view.multi_commit_details_drag = None;
                    if view.commit_details_bottom_drag.take().is_some() {
                        view.save_preferences();
                    }
                    view.file_viewer_ui.markdown_split_drag = None;
                }),
            );
        let root = if let Some(source) = self.fullscreen_diff {
            root.child(self.render_fullscreen_diff(source, cx))
        } else {
            root.child(self.titlebar(cx))
                .children(self.remote_progress_banner())
                .child(if self.workspace.ready && self.workspace.repos.is_empty() {
                    self.first_workspace(cx).into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .border_t_1()
                        .border_color(rgb(theme().border))
                        .child(self.rail(cx))
                        .when(self.sidebar_visible, |this| {
                            this.child(self.sidebar(sidebar_width, viewport_height, cx))
                                .child(self.sash(sidebar_width, cx))
                        })
                        .child(self.history(available, viewport_height, cx))
                        .into_any_element()
                })
                .child(self.status_bar(cx))
        };
        root.children(self.render_overlay(window, cx))
    }
}

fn rail_panel(panel: Panel) -> Panel {
    match panel {
        Panel::Commit | Panel::Worktrees | Panel::Stash => Panel::Repositories,
        _ => panel,
    }
}

fn format_sync_badge_count(count: u64) -> Option<String> {
    match count {
        0 => None,
        1..=999 => Some(count.to_string()),
        _ => Some("999+".to_owned()),
    }
}

fn format_remote_action_tip(
    op: RemoteOperation,
    active_branch: Option<&str>,
    active_write: Option<&githalo::workspace::ActiveWrite>,
    count: u64,
    has_sync_counts: bool,
    historical: bool,
) -> String {
    if let Some(write) = active_write {
        return match write.progress.as_deref() {
            Some(detail) => format!("{} · {detail}", write.label),
            None => write.label.clone(),
        };
    }
    let zh = i18n::is_zh();
    let branch_suffix = active_branch
        .filter(|b| !b.is_empty() && *b != "—")
        .map(|b| format!(" {b}"))
        .unwrap_or_default();
    let (base_zh, base_en, shortcut, count_zh, count_en, synced_zh, synced_en) = match op {
        RemoteOperation::Pull => (
            "拉取当前分支",
            "Pull Current Branch",
            concat!(primary_key!(), "T"),
            "待拉取",
            "to pull",
            "已与上游同步",
            "Up to date",
        ),
        RemoteOperation::Push => (
            "推送当前分支",
            "Push Current Branch",
            concat!(primary_key!(shift), "K"),
            "待推送",
            "to push",
            "暂无待推送提交",
            "Nothing to push",
        ),
    };
    let head = if zh {
        format!("{base_zh}{branch_suffix} ({shortcut})")
    } else {
        format!("{base_en}{branch_suffix} ({shortcut})")
    };
    if count > 0 && historical {
        if zh {
            format!("{head} · 上次缓存 {count} 个{count_zh}")
        } else {
            format!("{head} · {count} {count_en} (cached)")
        }
    } else if count > 0 {
        if zh {
            format!("{head} · {count} 个{count_zh}")
        } else {
            format!("{head} · {count} {count_en}")
        }
    } else if has_sync_counts && !historical {
        format!("{head} · {}", if zh { synced_zh } else { synced_en })
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{format_sync_badge_count, should_reload_on_window_activation};

    #[test]
    fn sync_badge_hides_zero_and_caps_large_counts() {
        assert_eq!(format_sync_badge_count(0), None);
        assert_eq!(format_sync_badge_count(1).as_deref(), Some("1"));
        assert_eq!(format_sync_badge_count(999).as_deref(), Some("999"));
        assert_eq!(format_sync_badge_count(1000).as_deref(), Some("999+"));
    }

    #[test]
    fn window_activation_reload_respects_suppression_and_cooldown() {
        let base = Instant::now();
        let after_cooldown = base + Duration::from_secs(5);

        assert!(!should_reload_on_window_activation(
            after_cooldown,
            Some(base),
            None,
            true,
            false,
        ));
        assert!(!should_reload_on_window_activation(
            after_cooldown,
            Some(base),
            None,
            false,
            true,
        ));
        assert!(!should_reload_on_window_activation(
            after_cooldown,
            Some(base),
            Some(after_cooldown + Duration::from_millis(500)),
            false,
            false,
        ));
        assert!(!should_reload_on_window_activation(
            base + Duration::from_secs(2),
            Some(base),
            None,
            false,
            false,
        ));
        assert!(should_reload_on_window_activation(
            after_cooldown,
            Some(base),
            Some(after_cooldown - Duration::from_millis(1)),
            false,
            false,
        ));
        assert!(should_reload_on_window_activation(
            after_cooldown,
            None,
            None,
            false,
            false,
        ));
    }
}

#[cfg(test)]
mod open_path_tests {
    use super::file_url_to_path;
    use std::path::PathBuf;

    #[test]
    fn file_urls_from_finder_decode_to_local_paths() {
        // Finder / `open` percent-encode spaces and non-ASCII names; the repo lookup needs the real path.
        assert_eq!(
            file_url_to_path("file:///Users/eric/Dev/my%20repo/"),
            Some(PathBuf::from("/Users/eric/Dev/my repo/"))
        );
        assert_eq!(
            file_url_to_path("file://localhost/tmp/%E4%BB%93%E5%BA%93"),
            Some(PathBuf::from("/tmp/仓库"))
        );
        assert_eq!(file_url_to_path("https://example.com/x"), None);
    }
}
