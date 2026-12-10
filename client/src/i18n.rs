//! Lightweight internationalization (Simplified Chinese & English) and UI preference persistence.
//!
//! By default the application follows the host OS language: Chinese locales resolve to
//! [`Locale::ZhCn`], and all other locales resolve to [`Locale::EnUs`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use crate::branch_ops::PullStrategy;
pub use crate::code_style::normalize_font_weight;
use crate::code_style::{
    CodeLineHeight, CodeStyleSnapshot, DEFAULT_CODE_FONT_SIZE, DEFAULT_CODE_FONT_WEIGHT,
    DEFAULT_TAB_SIZE, normalize_code_font_size, normalize_tab_size,
};
use crate::theme::{AccentColor, ThemePreference};

/// Active display locale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Locale {
    ZhCn = 0,
    EnUs = 1,
}

/// User-selected language preference.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LanguagePreference {
    #[default]
    System,
    ZhCn,
    EnUs,
}

impl LanguagePreference {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::ZhCn => "zh",
            Self::EnUs => "en",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh_cn" | "chinese" => Self::ZhCn,
            "en" | "en-us" | "en_us" | "english" => Self::EnUs,
            _ => Self::System,
        }
    }

    pub fn resolve(self) -> Locale {
        match self {
            Self::System => detect_system_locale(),
            Self::ZhCn => Locale::ZhCn,
            Self::EnUs => Locale::EnUs,
        }
    }
}

static ACTIVE_LOCALE: AtomicU8 = AtomicU8::new(Locale::ZhCn as u8);

/// Return the currently active locale.
pub fn current_locale() -> Locale {
    match ACTIVE_LOCALE.load(Ordering::Relaxed) {
        0 => Locale::ZhCn,
        _ => Locale::EnUs,
    }
}

/// Return `true` when the active locale is Simplified Chinese.
#[inline]
pub fn is_zh() -> bool {
    current_locale() == Locale::ZhCn
}

/// Set the active locale immediately.
pub fn set_locale(locale: Locale) {
    ACTIVE_LOCALE.store(locale as u8, Ordering::Relaxed);
}

/// Resolve and activate the locale for a given user preference.
pub fn apply_preference(preference: LanguagePreference) -> Locale {
    let locale = preference.resolve();
    set_locale(locale);
    locale
}

/// Choose between a Chinese literal and an English literal according to the active locale.
#[inline]
pub fn tr(zh: &'static str, en: &'static str) -> &'static str {
    if is_zh() { zh } else { en }
}

/// Detect the operating system locale: Chinese -> [`Locale::ZhCn`], anything else -> [`Locale::EnUs`].
///
/// Caches the OS probe result (`defaults read -g AppleLanguages` on macOS) so calling this during
/// UI rendering never spawns a subprocess on every frame.
pub fn detect_system_locale() -> Locale {
    if let Ok(explicit) = std::env::var("GITHALO_LANG")
        && let Some(locale) = parse_locale_hint(&explicit)
    {
        return locale;
    }

    static CACHED_LOCALE: std::sync::OnceLock<Locale> = std::sync::OnceLock::new();
    *CACHED_LOCALE.get_or_init(|| {
        // On macOS, GUI apps launched from Finder/Dock often lack LANG/LC_ALL, so consult
        // macOS system preferences first unless the user explicitly set LC_ALL/LC_MESSAGES/LANG.
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(value) = std::env::var(key)
                && let Some(locale) = parse_locale_hint(&value)
            {
                return locale;
            }
        }

        #[cfg(target_os = "macos")]
        if let Some(locale) = detect_macos_apple_languages() {
            return locale;
        }

        #[cfg(windows)]
        if let Some(locale) = crate::platform::ui_language() {
            return locale;
        }

        Locale::EnUs
    })
}

#[cfg(target_os = "macos")]
fn detect_macos_apple_languages() -> Option<Locale> {
    let output = Command::new("defaults")
        .args(["read", "-g", "AppleLanguages"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_apple_languages_plist(&text)
}

/// Parse the text output of `defaults read -g AppleLanguages` and resolve the primary language.
pub fn parse_apple_languages_plist(output: &str) -> Option<Locale> {
    for line in output.lines() {
        let trimmed = line
            .trim()
            .trim_matches(|c| matches!(c, '(' | ')' | ',' | '"' | '\'' | ';'));
        if trimmed.is_empty() {
            continue;
        }
        if let Some(locale) = parse_locale_hint(trimmed) {
            return Some(locale);
        }
    }
    None
}

/// Parse a POSIX or BCP-47 locale tag (`zh_CN.UTF-8`, `zh-Hans-CN`, `en_US`, `ja-JP`, etc.).
/// Returns `None` for neutral tags (`C`, `POSIX`, empty) so callers can fall back cleanly.
pub fn parse_locale_hint(raw: &str) -> Option<Locale> {
    let cleaned = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'));
    if cleaned.is_empty() {
        return None;
    }
    // Strip encoding / modifier (`UTF-8`, `@euro`) and region subtags (`-CN`, `_US`).
    let primary = cleaned
        .split(['.', '@', '-', '_', ':'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if primary.is_empty() || primary == "c" || primary == "posix" {
        return None;
    }
    if primary == "zh" || primary == "chinese" {
        Some(Locale::ZhCn)
    } else {
        Some(Locale::EnUs)
    }
}

/// Behavior when clicking a branch in the Log Branches sidebar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BranchClickMode {
    #[default]
    Filter,
    Navigate,
}

impl BranchClickMode {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Filter => "filter",
            Self::Navigate => "navigate",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "navigate" | "jump" => Self::Navigate,
            _ => Self::Filter,
        }
    }
}

/// View mode for Markdown files opened in the project file viewer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MarkdownViewMode {
    Source,
    #[default]
    Split,
    Preview,
}

impl MarkdownViewMode {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Split => "split",
            Self::Preview => "preview",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "source" => Self::Source,
            "preview" => Self::Preview,
            _ => Self::Split,
        }
    }
}

/// 后台静默自动获取远端更新的时间间隔。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AutoFetchInterval {
    Off,
    Minutes5,
    #[default]
    Minutes10,
    Minutes20,
    Minutes30,
}

/// 设置面板展示的自动 Fetch 间隔选项列表。
pub const AUTO_FETCH_INTERVALS: [AutoFetchInterval; 5] = [
    AutoFetchInterval::Off,
    AutoFetchInterval::Minutes5,
    AutoFetchInterval::Minutes10,
    AutoFetchInterval::Minutes20,
    AutoFetchInterval::Minutes30,
];

impl AutoFetchInterval {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minutes5 => "5m",
            Self::Minutes10 => "10m",
            Self::Minutes20 => "20m",
            Self::Minutes30 => "30m",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "disabled" => Self::Off,
            "5m" | "5" => Self::Minutes5,
            "10m" | "10" => Self::Minutes10,
            "20m" | "20" => Self::Minutes20,
            "30m" | "30" => Self::Minutes30,
            _ => Self::Minutes10,
        }
    }

    pub const fn duration(self) -> Option<Duration> {
        match self {
            Self::Off => None,
            Self::Minutes5 => Some(Duration::from_secs(5 * 60)),
            Self::Minutes10 => Some(Duration::from_secs(10 * 60)),
            Self::Minutes20 => Some(Duration::from_secs(20 * 60)),
            Self::Minutes30 => Some(Duration::from_secs(30 * 60)),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => tr("关闭", "Off"),
            Self::Minutes5 => tr("5 分钟", "5m"),
            Self::Minutes10 => tr("10 分钟", "10m"),
            Self::Minutes20 => tr("20 分钟", "20m"),
            Self::Minutes30 => tr("30 分钟", "30m"),
        }
    }
}

/// 后台静默自动获取远端更新的覆盖范围。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AutoFetchScope {
    #[default]
    ActiveRepo,
    ActiveAndVisibleTopLevel,
}

impl AutoFetchScope {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::ActiveRepo => "active",
            Self::ActiveAndVisibleTopLevel => "visible_top",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "visible_top" | "visible" => Self::ActiveAndVisibleTopLevel,
            _ => Self::ActiveRepo,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ActiveRepo => tr("仅当前选中仓库", "Active repository only"),
            Self::ActiveAndVisibleTopLevel => tr(
                "当前仓库与已展开的顶层仓库",
                "Active + expanded top-level repositories",
            ),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ActiveRepo => tr(
                "全量同步当前仓库的所有远端分支与标签（fetch --prune），对大量折叠子仓零额外开销",
                "Fetch all remote branches and tags for the selected repository with prune; zero overhead on collapsed sub-repositories",
            ),
            Self::ActiveAndVisibleTopLevel => tr(
                "当前仓库全量同步，其余已展开分组的顶层仓库低并发静默更新上游状态（不自动扫描折叠子仓）",
                "Full fetch for the selected repository plus low-concurrency upstream checks for expanded top-level repositories (never scans collapsed sub-repos)",
            ),
        }
    }
}

/// 提交历史视图中「提交详情与变更文件」面板的停靠位置。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CommitDetailsPosition {
    #[default]
    Right,
    Bottom,
}

impl CommitDetailsPosition {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Bottom => "bottom",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bottom" | "below" => Self::Bottom,
            _ => Self::Right,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Right => tr("右侧", "Right"),
            Self::Bottom => tr("底部", "Bottom"),
        }
    }
}

/// 提交详情置于底部时的默认高度（像素）。
pub const DEFAULT_COMMIT_DETAILS_BOTTOM_HEIGHT: u16 = 300;

/// 将提交详情底部高度约束在合理像素范围 `[180, 640]` 内。
pub fn normalize_commit_details_bottom_height(raw: u16) -> u16 {
    raw.clamp(180, 640)
}

/// Persisted lightweight desktop preferences stored next to the workspace database.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppPreferences {
    pub language: LanguagePreference,
    pub theme: ThemePreference,
    pub accent_color: AccentColor,
    pub ui_scale: u16,
    /// 全局代码字号（px，范围 10..=22，默认 13）。
    pub code_font_size: u16,
    /// 代码与 Diff 行距密度档位。
    pub code_line_height: CodeLineHeight,
    /// 自定义代码等宽字体名称（空串表示跟随平台默认字体）。
    pub code_font_family: String,
    /// Tab 缩进宽度（2 / 4 / 8，默认 4）。
    pub code_tab_size: u8,
    /// Diff 查看时是否全局忽略空白字符变更（`--ignore-all-space`）。
    pub diff_ignore_whitespace: bool,
    /// 是否在 Diff 与内置编辑器中可视化显示空白字符与行尾空白。
    pub diff_show_whitespace: bool,
    /// 内置代码编辑器默认是否开启软换行。
    pub editor_soft_wrap: bool,
    /// 内置代码编辑器默认是否显示行号。
    pub editor_show_line_numbers: bool,
    /// 内置代码编辑器默认是否显示 Git 行变更标记。
    pub editor_show_git_markers: bool,
    /// 内置代码编辑器默认是否开启行内 Git Blame。
    pub editor_show_inline_blame: bool,
    pub pull_strategy: PullStrategy,
    pub show_commit_details: bool,
    /// 提交详情面板停靠位置（右侧或底部，默认右侧）。
    pub commit_details_position: CommitDetailsPosition,
    /// 提交详情停靠在底部时的高度（像素，范围 180..=640）。
    pub commit_details_bottom_height: u16,
    pub diff_side_by_side: bool,
    pub show_branches_panel: bool,
    pub show_branches_drawer: bool,
    pub branches_group_by_dir: bool,
    pub branches_show_tags: bool,
    pub branches_only_favorites: bool,
    pub branches_click_mode: BranchClickMode,
    pub favorite_branches: BTreeSet<String>,
    pub commit_group_by_dir: bool,
    pub commit_staging_view: bool,
    pub commit_review_before: bool,
    pub commit_sign_off: bool,
    pub commit_no_verify: bool,
    pub commit_show_conventional: bool,
    pub show_changes_to_parents: bool,
    /// Markdown 文件打开时的默认显示模式（默认分屏并记忆上次选择）。
    pub markdown_view_mode: MarkdownViewMode,
    /// Markdown 预览右侧目录大纲（TOC）展开状态。
    pub markdown_show_toc: bool,
    /// 启动后在后台静默检查 GitHub 新版本（默认开启）。
    pub auto_check_updates: bool,
    /// 后台静默自动获取远端更新的间隔（默认每 10 分钟）。
    pub auto_fetch_interval: AutoFetchInterval,
    /// 后台静默自动获取远端更新的范围（默认仅当前选中仓库）。
    pub auto_fetch_scope: AutoFetchScope,
    /// 上次自动检查更新的 Unix 秒时间戳（用于 1 小时冷却节流）。
    pub last_update_check_epoch: u64,
    /// 用户主动选择「跳过此版本」的版本号（如 `0.8.1`）。
    pub skipped_update_version: String,
    /// Most recently visited worktree IDs, newest first.
    pub recent_repos: Vec<i64>,
    /// Custom drag-and-drop repository order per group (`0` = ungrouped, `> 0` = GroupId).
    pub group_repo_order: BTreeMap<i64, Vec<i64>>,
    /// Custom drag-and-drop nested child order per parent worktree ID (pinned ahead of alphabetical).
    pub nested_repo_order: BTreeMap<i64, Vec<i64>>,
    /// 全局自定义 Git 可执行文件或安装目录路径（留空则使用系统 `PATH` 中的 `git`）。
    pub git_path: String,
    /// 按项目根路径配置的独立 Git 覆盖映射（`repo_root -> git_path_or_dir`）。
    pub repo_git_paths: BTreeMap<String, String>,
    /// 默认本地仓库根目录（克隆远程仓库时用于自动补全完整目标路径）。
    pub default_clone_dir: String,
    /// Font family for the interface (empty = platform default).
    pub ui_font: String,
    /// Interface font weight (100-900, 400 = regular).
    pub ui_font_weight: u16,
    /// Code font weight (100-900, 400 = regular).
    pub code_font_weight: u16,
}

/// Allowed UI zoom percentage presets (90% .. 130%).
pub const UI_SCALE_PRESETS: [u16; 5] = [90, 100, 110, 120, 130];
pub const RECENT_REPO_LIMIT: usize = 8;

/// Clamp and snap a persisted or computed UI scale percentage into `[90, 130]`.
pub fn normalize_ui_scale(raw: u16) -> u16 {
    let clamped = raw.clamp(90, 130);
    // Round to nearest 5% so keyboard/menu zoom remains clean.
    ((clamped + 2) / 5) * 5
}

impl Default for AppPreferences {
    fn default() -> Self {
        let mut favorite_branches = BTreeSet::new();
        favorite_branches.insert("refs/heads/main".to_owned());
        favorite_branches.insert("refs/heads/master".to_owned());
        favorite_branches.insert("refs/remotes/origin/main".to_owned());
        favorite_branches.insert("refs/remotes/origin/master".to_owned());
        Self {
            language: LanguagePreference::System,
            theme: ThemePreference::System,
            accent_color: AccentColor::Default,
            ui_scale: 100,
            code_font_size: DEFAULT_CODE_FONT_SIZE,
            code_line_height: CodeLineHeight::Default,
            code_font_family: String::new(),
            code_tab_size: DEFAULT_TAB_SIZE,
            diff_ignore_whitespace: false,
            diff_show_whitespace: false,
            editor_soft_wrap: false,
            editor_show_line_numbers: true,
            editor_show_git_markers: true,
            editor_show_inline_blame: false,
            pull_strategy: PullStrategy::FastForwardOnly,
            show_commit_details: true,
            commit_details_position: CommitDetailsPosition::Right,
            commit_details_bottom_height: DEFAULT_COMMIT_DETAILS_BOTTOM_HEIGHT,
            diff_side_by_side: true,
            show_branches_panel: false,
            show_branches_drawer: true,
            branches_group_by_dir: true,
            branches_show_tags: true,
            branches_only_favorites: false,
            branches_click_mode: BranchClickMode::Filter,
            favorite_branches,
            commit_group_by_dir: true,
            commit_staging_view: true,
            commit_review_before: false,
            commit_sign_off: false,
            commit_no_verify: false,
            commit_show_conventional: false,
            show_changes_to_parents: false,
            markdown_view_mode: MarkdownViewMode::Split,
            markdown_show_toc: true,
            auto_check_updates: true,
            auto_fetch_interval: AutoFetchInterval::Minutes10,
            auto_fetch_scope: AutoFetchScope::ActiveRepo,
            last_update_check_epoch: 0,
            skipped_update_version: String::new(),
            recent_repos: Vec::new(),
            group_repo_order: BTreeMap::new(),
            nested_repo_order: BTreeMap::new(),
            git_path: String::new(),
            repo_git_paths: BTreeMap::new(),
            default_clone_dir: String::new(),
            ui_font: String::new(),
            ui_font_weight: 400,
            code_font_weight: DEFAULT_CODE_FONT_WEIGHT,
        }
    }
}

impl AppPreferences {
    /// 构造与当前偏好一致的代码排版快照，供启动时或保存前同步至全局原子状态。
    pub fn code_style_snapshot(&self) -> CodeStyleSnapshot {
        CodeStyleSnapshot {
            font_size: normalize_code_font_size(self.code_font_size),
            font_weight: normalize_font_weight(self.code_font_weight),
            line_height: self.code_line_height,
            font_family: self.code_font_family.trim().to_owned(),
            tab_size: normalize_tab_size(self.code_tab_size),
            show_whitespace: self.diff_show_whitespace,
            editor_soft_wrap: self.editor_soft_wrap,
            editor_show_line_numbers: self.editor_show_line_numbers,
            editor_show_git_markers: self.editor_show_git_markers,
            editor_show_inline_blame: self.editor_show_inline_blame,
        }
    }

    pub fn default_path() -> PathBuf {
        let mut path = crate::workspace::database_path();
        path.set_file_name("preferences.ini");
        path
    }

    pub fn load(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut prefs = Self::default();
        let mut has_branches_drawer_key = false;
        let mut has_code_font_size_key = false;
        let mut has_code_font_family_key = false;
        let mut legacy_code_font: Option<String> = None;
        let mut legacy_code_font_scale: Option<u16> = None;
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let parse_bool =
                |v: &str| !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0");
            match key.trim() {
                "language" => prefs.language = LanguagePreference::from_key(value),
                "theme" => prefs.theme = ThemePreference::from_key(value),
                "accent_color" => prefs.accent_color = AccentColor::from_key(value),
                "ui_scale" => {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        prefs.ui_scale = normalize_ui_scale(parsed);
                    }
                }
                "code_font_size" => {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        has_code_font_size_key = true;
                        prefs.code_font_size = normalize_code_font_size(parsed);
                    }
                }
                "code_line_height" => {
                    prefs.code_line_height = CodeLineHeight::from_key(value);
                }
                "code_font_family" => {
                    has_code_font_family_key = true;
                    prefs.code_font_family = decode_pref_value(value.trim());
                }
                "code_tab_size" => {
                    if let Ok(parsed) = value.trim().parse::<u8>() {
                        prefs.code_tab_size = normalize_tab_size(parsed);
                    }
                }
                "diff_ignore_whitespace" => prefs.diff_ignore_whitespace = parse_bool(value),
                "diff_show_whitespace" => prefs.diff_show_whitespace = parse_bool(value),
                "editor_soft_wrap" => prefs.editor_soft_wrap = parse_bool(value),
                "editor_show_line_numbers" => prefs.editor_show_line_numbers = parse_bool(value),
                "editor_show_git_markers" => prefs.editor_show_git_markers = parse_bool(value),
                "editor_show_inline_blame" => prefs.editor_show_inline_blame = parse_bool(value),
                "pull_strategy" => {
                    prefs.pull_strategy = match value.trim().to_ascii_lowercase().as_str() {
                        "merge" => PullStrategy::Merge,
                        "rebase" => PullStrategy::Rebase,
                        _ => PullStrategy::FastForwardOnly,
                    };
                }
                "show_commit_details" => prefs.show_commit_details = parse_bool(value),
                "commit_details_position" => {
                    prefs.commit_details_position = CommitDetailsPosition::from_key(value);
                }
                "commit_details_bottom_height" => {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        prefs.commit_details_bottom_height =
                            normalize_commit_details_bottom_height(parsed);
                    }
                }
                "diff_side_by_side" => prefs.diff_side_by_side = parse_bool(value),
                "show_branches_panel" => prefs.show_branches_panel = parse_bool(value),
                "show_branches_drawer" => {
                    has_branches_drawer_key = true;
                    prefs.show_branches_drawer = parse_bool(value);
                }
                "branches_group_by_dir" => prefs.branches_group_by_dir = parse_bool(value),
                "branches_show_tags" => prefs.branches_show_tags = parse_bool(value),
                "branches_only_favorites" => prefs.branches_only_favorites = parse_bool(value),
                "branches_click_mode" => {
                    prefs.branches_click_mode = BranchClickMode::from_key(value);
                }
                "favorite_branches" => {
                    prefs.favorite_branches = value
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect();
                }
                "commit_group_by_dir" => prefs.commit_group_by_dir = parse_bool(value),
                "commit_staging_view" => prefs.commit_staging_view = parse_bool(value),
                "commit_review_before" => prefs.commit_review_before = parse_bool(value),
                "commit_sign_off" => prefs.commit_sign_off = parse_bool(value),
                "commit_no_verify" => prefs.commit_no_verify = parse_bool(value),
                "commit_show_conventional" => prefs.commit_show_conventional = parse_bool(value),
                "show_changes_to_parents" => prefs.show_changes_to_parents = parse_bool(value),
                "markdown_view_mode" => {
                    prefs.markdown_view_mode = MarkdownViewMode::from_key(value);
                }
                "markdown_show_toc" => prefs.markdown_show_toc = parse_bool(value),
                "auto_check_updates" => prefs.auto_check_updates = parse_bool(value),
                "auto_fetch_interval" => {
                    prefs.auto_fetch_interval = AutoFetchInterval::from_key(value);
                }
                "auto_fetch_scope" => {
                    prefs.auto_fetch_scope = AutoFetchScope::from_key(value);
                }
                "recent_repos" => {
                    prefs.recent_repos = parse_id_list(value);
                    prefs.recent_repos.truncate(RECENT_REPO_LIMIT);
                }
                "last_update_check_epoch" => {
                    if let Ok(ts) = value.trim().parse::<u64>() {
                        prefs.last_update_check_epoch = ts;
                    }
                }
                "skipped_update_version" => {
                    prefs.skipped_update_version = value.trim().to_owned();
                }
                "git_path" => {
                    prefs.git_path = decode_pref_value(value.trim());
                }
                "default_clone_dir" => {
                    prefs.default_clone_dir = decode_pref_value(value.trim());
                }
                "ui_font" => {
                    prefs.ui_font = decode_pref_value(value.trim());
                }
                "code_font" => {
                    legacy_code_font = Some(decode_pref_value(value.trim()));
                }
                "ui_font_weight" => {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        prefs.ui_font_weight = normalize_font_weight(parsed);
                    }
                }
                "code_font_weight" => {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        prefs.code_font_weight = normalize_font_weight(parsed);
                    }
                }
                "code_font_scale" => {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        legacy_code_font_scale = Some(((parsed.clamp(70, 200) + 2) / 5) * 5);
                    }
                }
                "repo_git_override" => {
                    if let Some((repo_raw, git_raw)) = value.trim().split_once('|') {
                        let repo = decode_pref_value(repo_raw);
                        let git = decode_pref_value(git_raw);
                        if !repo.is_empty() && !git.is_empty() {
                            prefs.repo_git_paths.insert(repo, git);
                        }
                    }
                }
                other => {
                    if let Some(raw_group) = other.strip_prefix("group_repo_order_")
                        && let Ok(group_key) = raw_group.parse::<i64>()
                    {
                        let ids = parse_id_list(value);
                        if !ids.is_empty() {
                            prefs.group_repo_order.insert(group_key, ids);
                        }
                    } else if let Some(raw_parent) = other.strip_prefix("nested_repo_order_")
                        && let Ok(parent_key) = raw_parent.parse::<i64>()
                    {
                        let ids = parse_id_list(value);
                        if !ids.is_empty() {
                            prefs.nested_repo_order.insert(parent_key, ids);
                        }
                    }
                }
            }
        }
        if !has_branches_drawer_key {
            prefs.show_branches_drawer = true;
            prefs.show_branches_panel = false;
        }
        if !has_code_font_family_key
            && let Some(font) = legacy_code_font
            && !font.trim().is_empty()
        {
            prefs.code_font_family = font;
        }
        if !has_code_font_size_key && let Some(scale) = legacy_code_font_scale {
            let px = (f32::from(DEFAULT_CODE_FONT_SIZE) * f32::from(scale) / 100.0).round() as u16;
            prefs.code_font_size = normalize_code_font_size(px);
        }
        prefs
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let pull_key = match self.pull_strategy {
            PullStrategy::FastForwardOnly => "ff",
            PullStrategy::Merge => "merge",
            PullStrategy::Rebase => "rebase",
        };
        let favorites = self
            .favorite_branches
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(",");
        let mut content = format!(
            "language={}\ntheme={}\naccent_color={}\nui_scale={}\ncode_font_size={}\ncode_line_height={}\ncode_font_family={}\ncode_tab_size={}\ndiff_ignore_whitespace={}\ndiff_show_whitespace={}\neditor_soft_wrap={}\neditor_show_line_numbers={}\neditor_show_git_markers={}\neditor_show_inline_blame={}\npull_strategy={}\nshow_commit_details={}\ncommit_details_position={}\ncommit_details_bottom_height={}\ndiff_side_by_side={}\nshow_branches_panel={}\nshow_branches_drawer={}\nbranches_group_by_dir={}\nbranches_show_tags={}\nbranches_only_favorites={}\nbranches_click_mode={}\nfavorite_branches={}\ncommit_group_by_dir={}\ncommit_staging_view={}\ncommit_review_before={}\ncommit_sign_off={}\ncommit_no_verify={}\ncommit_show_conventional={}\nshow_changes_to_parents={}\nmarkdown_view_mode={}\nmarkdown_show_toc={}\nauto_check_updates={}\nauto_fetch_interval={}\nauto_fetch_scope={}\nlast_update_check_epoch={}\nskipped_update_version={}\ngit_path={}\ndefault_clone_dir={}\nui_font={}\nui_font_weight={}\ncode_font_weight={}\n",
            self.language.as_key(),
            self.theme.as_key(),
            self.accent_color.as_key(),
            normalize_ui_scale(self.ui_scale),
            normalize_code_font_size(self.code_font_size),
            self.code_line_height.as_key(),
            encode_pref_value(self.code_font_family.trim()),
            normalize_tab_size(self.code_tab_size),
            self.diff_ignore_whitespace,
            self.diff_show_whitespace,
            self.editor_soft_wrap,
            self.editor_show_line_numbers,
            self.editor_show_git_markers,
            self.editor_show_inline_blame,
            pull_key,
            self.show_commit_details,
            self.commit_details_position.as_key(),
            normalize_commit_details_bottom_height(self.commit_details_bottom_height),
            self.diff_side_by_side,
            self.show_branches_panel,
            self.show_branches_drawer,
            self.branches_group_by_dir,
            self.branches_show_tags,
            self.branches_only_favorites,
            self.branches_click_mode.as_key(),
            favorites,
            self.commit_group_by_dir,
            self.commit_staging_view,
            self.commit_review_before,
            self.commit_sign_off,
            self.commit_no_verify,
            self.commit_show_conventional,
            self.show_changes_to_parents,
            self.markdown_view_mode.as_key(),
            self.markdown_show_toc,
            self.auto_check_updates,
            self.auto_fetch_interval.as_key(),
            self.auto_fetch_scope.as_key(),
            self.last_update_check_epoch,
            self.skipped_update_version,
            encode_pref_value(self.git_path.trim()),
            encode_pref_value(&self.default_clone_dir),
            encode_pref_value(self.ui_font.trim()),
            normalize_font_weight(self.ui_font_weight),
            normalize_font_weight(self.code_font_weight),
        );
        if !self.recent_repos.is_empty() {
            let ids = self
                .recent_repos
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            content.push_str(&format!("recent_repos={ids}\n"));
        }
        for (&group_key, ids) in &self.group_repo_order {
            if !ids.is_empty() {
                let joined = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                content.push_str(&format!("group_repo_order_{group_key}={joined}\n"));
            }
        }
        for (&parent_key, ids) in &self.nested_repo_order {
            if !ids.is_empty() {
                let joined = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
                content.push_str(&format!("nested_repo_order_{parent_key}={joined}\n"));
            }
        }
        for (repo, git_path) in &self.repo_git_paths {
            let git_path = git_path.trim();
            if !repo.trim().is_empty() && !git_path.is_empty() {
                content.push_str(&format!(
                    "repo_git_override={}|{}\n",
                    encode_pref_value(repo),
                    encode_pref_value(git_path),
                ));
            }
        }
        fs::write(path, content).map_err(|e| e.to_string())
    }
}

fn encode_pref_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '|' => out.push_str("%7C"),
            ' ' => out.push_str("%20"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            _ => out.push(ch),
        }
    }
    out
}

fn decode_pref_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(after) = tail.strip_prefix("%25") {
            out.push('%');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%20") {
            out.push(' ');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%7C") {
            out.push('|');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%7c") {
            out.push('|');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%0D") {
            out.push('\r');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%0d") {
            out.push('\r');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%0A") {
            out.push('\n');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("%0a") {
            out.push('\n');
            rest = after;
        } else {
            out.push('%');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn parse_id_list(raw: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        if let Ok(id) = part.trim().parse::<i64>()
            && id > 0
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_hint_maps_chinese_to_zh_and_others_to_en() {
        assert_eq!(parse_locale_hint("zh_CN.UTF-8"), Some(Locale::ZhCn));
        assert_eq!(parse_locale_hint("zh-Hans-CN"), Some(Locale::ZhCn));
        assert_eq!(parse_locale_hint("zh-Hant-TW"), Some(Locale::ZhCn));
        assert_eq!(parse_locale_hint("zh"), Some(Locale::ZhCn));
        assert_eq!(parse_locale_hint("en_US.UTF-8"), Some(Locale::EnUs));
        assert_eq!(parse_locale_hint("ja-JP"), Some(Locale::EnUs));
        assert_eq!(parse_locale_hint("fr_FR"), Some(Locale::EnUs));
        assert_eq!(parse_locale_hint("C"), None);
        assert_eq!(parse_locale_hint("POSIX"), None);
        assert_eq!(parse_locale_hint(""), None);
    }

    #[test]
    fn apple_languages_plist_uses_primary_entry() {
        let zh_first = "(\n    \"zh-Hans-CN\",\n    \"en-US\"\n)\n";
        assert_eq!(parse_apple_languages_plist(zh_first), Some(Locale::ZhCn));

        let en_first = "(\n    \"en-US\",\n    \"zh-Hans-CN\"\n)\n";
        assert_eq!(parse_apple_languages_plist(en_first), Some(Locale::EnUs));

        let ja_first = "(\n    \"ja-JP\",\n    \"zh-Hans-CN\"\n)\n";
        assert_eq!(parse_apple_languages_plist(ja_first), Some(Locale::EnUs));
    }

    #[test]
    fn preferences_round_trip_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.ini");
        assert!(AppPreferences::default().branches_show_tags);
        assert_eq!(AppPreferences::load(&path), AppPreferences::default());

        let mut favorites = BTreeSet::new();
        favorites.insert("refs/heads/main".to_owned());
        favorites.insert("refs/heads/release/v1".to_owned());
        let mut group_repo_order = BTreeMap::new();
        group_repo_order.insert(0, vec![9, 3]);
        group_repo_order.insert(2, vec![12, 4, 7]);
        let mut nested_repo_order = BTreeMap::new();
        nested_repo_order.insert(42, vec![101, 55, 88]);
        let mut repo_git_paths = BTreeMap::new();
        repo_git_paths.insert(
            "/Users/dev/项目 A|100%=test".to_owned(),
            "/opt/homebrew/opt/git/bin/git".to_owned(),
        );
        repo_git_paths.insert(
            r"C:\Work\My Repo".to_owned(),
            r"D:\Tools\Git\cmd\git.exe".to_owned(),
        );
        repo_git_paths.insert(
            r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo ".to_owned(),
            "/usr/bin/git".to_owned(),
        );
        let saved = AppPreferences {
            language: LanguagePreference::EnUs,
            theme: ThemePreference::Light,
            accent_color: AccentColor::Custom(0x7c3aed),
            ui_scale: 110,
            code_font_size: 16,
            code_line_height: CodeLineHeight::Relaxed,
            code_font_family: "Fira Code".to_owned(),
            code_tab_size: 2,
            diff_ignore_whitespace: true,
            diff_show_whitespace: true,
            editor_soft_wrap: true,
            editor_show_line_numbers: false,
            editor_show_git_markers: false,
            editor_show_inline_blame: true,
            pull_strategy: PullStrategy::Rebase,
            show_commit_details: false,
            commit_details_position: CommitDetailsPosition::Bottom,
            commit_details_bottom_height: 412,
            diff_side_by_side: false,
            show_branches_panel: true,
            show_branches_drawer: false,
            branches_group_by_dir: false,
            branches_show_tags: false,
            branches_only_favorites: true,
            branches_click_mode: BranchClickMode::Navigate,
            favorite_branches: favorites,
            commit_group_by_dir: false,
            commit_staging_view: true,
            commit_review_before: true,
            commit_sign_off: true,
            commit_no_verify: true,
            commit_show_conventional: true,
            show_changes_to_parents: true,
            markdown_view_mode: MarkdownViewMode::Preview,
            markdown_show_toc: false,
            auto_check_updates: false,
            auto_fetch_interval: AutoFetchInterval::Minutes20,
            auto_fetch_scope: AutoFetchScope::ActiveAndVisibleTopLevel,
            last_update_check_epoch: 1_795_740_000,
            skipped_update_version: "0.8.1".to_owned(),
            recent_repos: vec![12, 8, 3],
            group_repo_order,
            nested_repo_order,
            git_path: "/usr/local/git/bin".to_owned(),
            repo_git_paths,
            default_clone_dir: r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\work ".to_owned(),
            ui_font: "Inter Display".to_owned(),
            ui_font_weight: 300,
            code_font_weight: 500,
        };
        saved.save(&path).unwrap();
        assert_eq!(AppPreferences::load(&path), saved);
    }

    #[test]
    fn markdown_view_mode_parses_and_defaults_to_split() {
        assert_eq!(MarkdownViewMode::default(), MarkdownViewMode::Split);
        assert_eq!(
            MarkdownViewMode::from_key("source"),
            MarkdownViewMode::Source
        );
        assert_eq!(
            MarkdownViewMode::from_key("PREVIEW"),
            MarkdownViewMode::Preview
        );
        assert_eq!(MarkdownViewMode::from_key("split"), MarkdownViewMode::Split);
        assert_eq!(
            MarkdownViewMode::from_key("unknown"),
            MarkdownViewMode::Split
        );
    }

    #[test]
    fn auto_fetch_preferences_round_trip_and_fallback_cleanly() {
        assert_eq!(AutoFetchInterval::default(), AutoFetchInterval::Minutes10);
        assert_eq!(AutoFetchScope::default(), AutoFetchScope::ActiveRepo);
        assert_eq!(AutoFetchInterval::Off.duration(), None);
        assert_eq!(
            AutoFetchInterval::Minutes5.duration(),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            AutoFetchInterval::Minutes10.duration(),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            AutoFetchInterval::Minutes20.duration(),
            Some(Duration::from_secs(1200))
        );
        assert_eq!(
            AutoFetchInterval::Minutes30.duration(),
            Some(Duration::from_secs(1800))
        );
        assert_eq!(AutoFetchInterval::from_key("OFF"), AutoFetchInterval::Off);
        assert_eq!(
            AutoFetchInterval::from_key("5m"),
            AutoFetchInterval::Minutes5
        );
        assert_eq!(
            AutoFetchInterval::from_key("unknown"),
            AutoFetchInterval::Minutes10
        );
        assert_eq!(
            AutoFetchScope::from_key("visible_top"),
            AutoFetchScope::ActiveAndVisibleTopLevel
        );
        assert_eq!(
            AutoFetchScope::from_key("unknown"),
            AutoFetchScope::ActiveRepo
        );

        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("legacy.ini");
        fs::write(&legacy_path, "language=zh\ntheme=dark\n").unwrap();
        let loaded = AppPreferences::load(&legacy_path);
        assert_eq!(loaded.auto_fetch_interval, AutoFetchInterval::Minutes10);
        assert_eq!(loaded.auto_fetch_scope, AutoFetchScope::ActiveRepo);
        assert_eq!(loaded.commit_details_position, CommitDetailsPosition::Right);
        assert_eq!(
            loaded.commit_details_bottom_height,
            DEFAULT_COMMIT_DETAILS_BOTTOM_HEIGHT
        );
        assert!(loaded.git_path.is_empty());
        assert!(loaded.repo_git_paths.is_empty());
        assert!(loaded.default_clone_dir.is_empty());
        assert_eq!(loaded.code_font_size, DEFAULT_CODE_FONT_SIZE);
        assert_eq!(loaded.code_line_height, CodeLineHeight::Default);
        assert!(loaded.code_font_family.is_empty());
        assert_eq!(loaded.code_tab_size, DEFAULT_TAB_SIZE);
        assert!(!loaded.diff_ignore_whitespace);
        assert!(!loaded.diff_show_whitespace);
        assert!(!loaded.editor_soft_wrap);
        assert!(loaded.editor_show_line_numbers);
        assert!(loaded.editor_show_git_markers);
        assert!(!loaded.editor_show_inline_blame);
        assert!(loaded.branches_show_tags);
    }

    #[test]
    fn commit_details_position_and_height_normalize_cleanly() {
        assert_eq!(
            CommitDetailsPosition::default(),
            CommitDetailsPosition::Right
        );
        assert_eq!(
            CommitDetailsPosition::from_key("bottom"),
            CommitDetailsPosition::Bottom
        );
        assert_eq!(
            CommitDetailsPosition::from_key("BELOW"),
            CommitDetailsPosition::Bottom
        );
        assert_eq!(
            CommitDetailsPosition::from_key("unknown"),
            CommitDetailsPosition::Right
        );
        assert_eq!(normalize_commit_details_bottom_height(90), 180);
        assert_eq!(normalize_commit_details_bottom_height(320), 320);
        assert_eq!(normalize_commit_details_bottom_height(999), 640);
    }
}
