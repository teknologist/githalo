//! 全局代码排版、字体与编辑器显示偏好状态。
//!
//! 采用无锁原子全局状态与写时同步策略，保证 Diff、内置代码编辑器、Blame 与 Markdown
//! 代码块等热路径在渲染帧中以纳秒级读取当前排版参数，不阻塞主线程。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use crate::i18n::tr;

/// 代码字号最小值（px）。
pub const MIN_CODE_FONT_SIZE: u16 = 10;
/// 代码字号最大值（px）。
pub const MAX_CODE_FONT_SIZE: u16 = 22;
/// 代码字号默认值（px）。
pub const DEFAULT_CODE_FONT_SIZE: u16 = 13;
/// Default code font weight (CSS 100-900, 400 = regular).
pub const DEFAULT_CODE_FONT_WEIGHT: u16 = 400;
/// 代码字号快捷预设档位（px）。
pub const CODE_FONT_SIZE_PRESETS: [u16; 4] = [12, 14, 16, 18];

/// Tab 默认缩进宽度。
pub const DEFAULT_TAB_SIZE: u8 = 4;
/// Tab 缩进宽度预设档位。
pub const TAB_SIZE_PRESETS: [u8; 3] = [2, 4, 8];

/// 将代码字号约束在合法范围 `[10, 22]` 内。
#[inline]
pub fn normalize_code_font_size(raw: u16) -> u16 {
    raw.clamp(MIN_CODE_FONT_SIZE, MAX_CODE_FONT_SIZE)
}

/// Clamps a font weight to CSS-style steps of 100 between 100 and 900.
#[inline]
pub fn normalize_font_weight(raw: u16) -> u16 {
    ((raw.clamp(100, 900) + 50) / 100) * 100
}

/// 将 Tab 缩进宽度规整为 `2`、`4` 或 `8`。
#[inline]
pub fn normalize_tab_size(raw: u8) -> u8 {
    if raw <= 2 {
        2
    } else if raw <= 6 {
        4
    } else {
        8
    }
}

/// 代码与差异行距密度档位。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum CodeLineHeight {
    Compact = 0,
    #[default]
    Default = 1,
    Relaxed = 2,
}

impl CodeLineHeight {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Default => "default",
            Self::Relaxed => "relaxed",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" | "tight" => Self::Compact,
            "relaxed" | "loose" => Self::Relaxed,
            _ => Self::Default,
        }
    }

    /// 相对代码字号的行高比例。
    #[inline]
    pub fn ratio(self) -> f32 {
        match self {
            Self::Compact => 1.45,
            Self::Default => 1.60,
            Self::Relaxed => 1.75,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => tr("紧凑", "Compact"),
            Self::Default => tr("标准", "Standard"),
            Self::Relaxed => tr("舒展", "Relaxed"),
        }
    }

    #[inline]
    fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::Compact,
            2 => Self::Relaxed,
            _ => Self::Default,
        }
    }
}

/// 全局代码与编辑器显示配置快照。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodeStyleSnapshot {
    pub font_size: u16,
    pub font_weight: u16,
    pub line_height: CodeLineHeight,
    pub font_family: String,
    pub tab_size: u8,
    pub show_whitespace: bool,
    pub editor_soft_wrap: bool,
    pub editor_show_line_numbers: bool,
    pub editor_show_git_markers: bool,
    pub editor_show_inline_blame: bool,
}

impl Default for CodeStyleSnapshot {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_CODE_FONT_SIZE,
            font_weight: DEFAULT_CODE_FONT_WEIGHT,
            line_height: CodeLineHeight::Default,
            font_family: String::new(),
            tab_size: DEFAULT_TAB_SIZE,
            show_whitespace: false,
            editor_soft_wrap: false,
            editor_show_line_numbers: true,
            editor_show_git_markers: true,
            editor_show_inline_blame: false,
        }
    }
}

static ACTIVE_FONT_SIZE: AtomicU16 = AtomicU16::new(DEFAULT_CODE_FONT_SIZE);
static ACTIVE_FONT_WEIGHT: AtomicU16 = AtomicU16::new(DEFAULT_CODE_FONT_WEIGHT);
static ACTIVE_LINE_HEIGHT: AtomicU8 = AtomicU8::new(CodeLineHeight::Default as u8);
static ACTIVE_TAB_SIZE: AtomicU8 = AtomicU8::new(DEFAULT_TAB_SIZE);
static ACTIVE_SHOW_WHITESPACE: AtomicBool = AtomicBool::new(false);
static ACTIVE_EDITOR_SOFT_WRAP: AtomicBool = AtomicBool::new(false);
static ACTIVE_EDITOR_LINE_NUMBERS: AtomicBool = AtomicBool::new(true);
static ACTIVE_EDITOR_GIT_MARKERS: AtomicBool = AtomicBool::new(true);
static ACTIVE_EDITOR_INLINE_BLAME: AtomicBool = AtomicBool::new(false);
static ACTIVE_STYLE_REV: AtomicU64 = AtomicU64::new(1);
static ACTIVE_FONT_FAMILY: OnceLock<RwLock<String>> = OnceLock::new();

#[inline]
fn font_family_lock() -> &'static RwLock<String> {
    ACTIVE_FONT_FAMILY.get_or_init(|| RwLock::new(String::new()))
}

/// 同步更新全局代码排版与编辑器默认偏好。
///
/// 仅当字号、行距、字体或 Tab 宽度变化时递增版号，用于触发编辑器换行缓存刷新，
/// 切换空白字符可视化或行标记开关不会引发全量重测。
pub fn apply_code_style(snapshot: &CodeStyleSnapshot) {
    let next_size = normalize_code_font_size(snapshot.font_size);
    let next_weight = normalize_font_weight(snapshot.font_weight);
    let next_lh = snapshot.line_height as u8;
    let next_tab = normalize_tab_size(snapshot.tab_size);
    let next_font = snapshot.font_family.trim().to_owned();

    let prev_size = ACTIVE_FONT_SIZE.swap(next_size, Ordering::Relaxed);
    let prev_weight = ACTIVE_FONT_WEIGHT.swap(next_weight, Ordering::Relaxed);
    let prev_lh = ACTIVE_LINE_HEIGHT.swap(next_lh, Ordering::Relaxed);
    let prev_tab = ACTIVE_TAB_SIZE.swap(next_tab, Ordering::Relaxed);

    let font_changed = {
        let mut guard = font_family_lock()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if *guard != next_font {
            *guard = next_font;
            true
        } else {
            false
        }
    };

    ACTIVE_SHOW_WHITESPACE.store(snapshot.show_whitespace, Ordering::Relaxed);
    ACTIVE_EDITOR_SOFT_WRAP.store(snapshot.editor_soft_wrap, Ordering::Relaxed);
    ACTIVE_EDITOR_LINE_NUMBERS.store(snapshot.editor_show_line_numbers, Ordering::Relaxed);
    ACTIVE_EDITOR_GIT_MARKERS.store(snapshot.editor_show_git_markers, Ordering::Relaxed);
    ACTIVE_EDITOR_INLINE_BLAME.store(snapshot.editor_show_inline_blame, Ordering::Relaxed);

    if prev_size != next_size
        || prev_weight != next_weight
        || prev_lh != next_lh
        || prev_tab != next_tab
        || font_changed
    {
        ACTIVE_STYLE_REV.fetch_add(1, Ordering::Relaxed);
    }
}

/// 当前代码字号（px）。
#[inline]
pub fn font_size() -> u16 {
    ACTIVE_FONT_SIZE.load(Ordering::Relaxed)
}

/// Current code font weight (100-900).
#[inline]
pub fn font_weight() -> u16 {
    ACTIVE_FONT_WEIGHT.load(Ordering::Relaxed)
}

/// 当前代码字号（f32 像素）。
#[inline]
pub fn font_size_px() -> f32 {
    f32::from(font_size())
}

/// 当前代码行距档位。
#[inline]
pub fn line_height() -> CodeLineHeight {
    CodeLineHeight::from_u8(ACTIVE_LINE_HEIGHT.load(Ordering::Relaxed))
}

/// 当前代码行高（像素），与 `uniform_list` 及代码编辑器行高严格一致。
#[inline]
pub fn row_height_px() -> f32 {
    let size = font_size_px();
    (size * line_height().ratio()).round().max(size + 4.0)
}

/// 平台默认等宽字体名。
#[inline]
pub const fn default_mono_font() -> &'static str {
    if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "windows") {
        "Consolas"
    } else {
        "DejaVu Sans Mono"
    }
}

/// 读取用户显式设置的字体名（空串表示跟随系统默认）。
pub fn custom_font_family() -> String {
    font_family_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 获取当前生效的代码字体名（未设置时自动回退至平台默认等宽字体）。
pub fn font_family() -> String {
    let custom = custom_font_family();
    if custom.is_empty() {
        default_mono_font().to_owned()
    } else {
        custom
    }
}

/// 当前 Tab 缩进宽度（2 / 4 / 8）。
#[inline]
pub fn tab_size() -> u8 {
    ACTIVE_TAB_SIZE.load(Ordering::Relaxed)
}

/// 是否显示空白字符指示标记。
#[inline]
pub fn show_whitespace() -> bool {
    ACTIVE_SHOW_WHITESPACE.load(Ordering::Relaxed)
}

/// 排版属性代次（字号、行距、字体、Tab 宽度变化时递增）。
#[inline]
pub fn style_revision() -> u64 {
    ACTIVE_STYLE_REV.load(Ordering::Relaxed)
}

/// 内置代码编辑器默认是否开启软换行。
#[inline]
pub fn editor_soft_wrap() -> bool {
    ACTIVE_EDITOR_SOFT_WRAP.load(Ordering::Relaxed)
}

/// 内置代码编辑器默认是否显示行号。
#[inline]
pub fn editor_show_line_numbers() -> bool {
    ACTIVE_EDITOR_LINE_NUMBERS.load(Ordering::Relaxed)
}

/// 内置代码编辑器默认是否显示 Git 行变更标记。
#[inline]
pub fn editor_show_git_markers() -> bool {
    ACTIVE_EDITOR_GIT_MARKERS.load(Ordering::Relaxed)
}

/// 内置代码编辑器默认是否开启行内 Git Blame。
#[inline]
pub fn editor_show_inline_blame() -> bool {
    ACTIVE_EDITOR_INLINE_BLAME.load(Ordering::Relaxed)
}

/// 估算当前字号下的等宽单字符像素宽度，用于横向滚动与折行预估。
#[inline]
pub fn mono_char_width_px() -> f32 {
    font_size_px() * 0.64
}

/// 左右并排 Diff 中央行号列像素宽度。
#[inline]
pub fn diff_gutter_num_width_px() -> f32 {
    (font_size_px() * 3.1).round().clamp(38.0, 62.0)
}

/// Diff 与编辑器行号字号（像素）。
#[inline]
pub fn diff_gutter_font_size_px() -> f32 {
    (font_size_px() * 0.88).clamp(9.5, 16.0)
}

/// 统一视图 Diff 行号列像素宽度。
#[inline]
pub fn unified_gutter_num_width_px() -> f32 {
    (font_size_px() * 3.25).round().clamp(38.0, 64.0)
}

/// 内置代码编辑器行号区域像素宽度。
#[inline]
pub fn editor_gutter_width_px(digits: usize) -> f32 {
    (digits.max(3) as f32 * (font_size_px() * 0.60) + 18.0).ceil()
}

/// 从系统全部字体名称中筛选常见等宽/编程字体，去重并按阅读友好顺序排列。
pub fn filter_monospace_fonts(all_fonts: &[String]) -> Vec<String> {
    const KEYWORDS: &[&str] = &[
        "mono",
        "code",
        "consol",
        "menlo",
        "monaco",
        "courier",
        "hack",
        "inconsolata",
        "iosevka",
        "fira",
        "cascadia",
        "caskaydia",
        "meslo",
        "sarasa",
        "maple",
        "fixed",
        "term",
        "nerd",
        "anonymous pro",
        "victor",
        "fantasque",
        "dank",
        "operator",
        "pragmata",
        "andale",
        "lucide console",
        "lucida console",
    ];

    let mut seen = HashSet::new();
    let mut matched = Vec::new();
    for raw in all_fonts {
        let name = raw.trim();
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if !KEYWORDS.iter().any(|kw| lower.contains(kw)) {
            continue;
        }
        if seen.insert(lower) {
            matched.push(name.to_owned());
        }
    }

    let default_lower = default_mono_font().to_ascii_lowercase();
    matched.sort_by(|a, b| {
        let a_default = a.to_ascii_lowercase() == default_lower;
        let b_default = b.to_ascii_lowercase() == default_lower;
        b_default
            .cmp(&a_default)
            .then_with(|| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()))
    });
    matched
}

#[doc(hidden)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_font_size_and_tab_size_normalize_within_bounds() {
        assert_eq!(normalize_code_font_size(4), MIN_CODE_FONT_SIZE);
        assert_eq!(normalize_code_font_size(13), 13);
        assert_eq!(normalize_code_font_size(99), MAX_CODE_FONT_SIZE);

        assert_eq!(normalize_tab_size(0), 2);
        assert_eq!(normalize_tab_size(2), 2);
        assert_eq!(normalize_tab_size(3), 4);
        assert_eq!(normalize_tab_size(4), 4);
        assert_eq!(normalize_tab_size(7), 8);
        assert_eq!(normalize_tab_size(16), 8);
    }

    #[test]
    fn line_height_keys_and_row_height_scale_consistently() {
        assert_eq!(CodeLineHeight::default(), CodeLineHeight::Default);
        assert_eq!(CodeLineHeight::from_key("compact"), CodeLineHeight::Compact);
        assert_eq!(CodeLineHeight::from_key("RELAXED"), CodeLineHeight::Relaxed);
        assert_eq!(CodeLineHeight::from_key("unknown"), CodeLineHeight::Default);

        assert!((CodeLineHeight::Compact.ratio() - 1.45).abs() < 1e-4);
        assert!((CodeLineHeight::Default.ratio() - 1.60).abs() < 1e-4);
        assert!((CodeLineHeight::Relaxed.ratio() - 1.75).abs() < 1e-4);
    }

    #[test]
    fn filter_monospace_fonts_dedups_skips_hidden_and_prioritizes_default() {
        let input = vec![
            ".SF NS Mono".to_owned(),
            "Helvetica Neue".to_owned(),
            "  Fira Code  ".to_owned(),
            "fira code".to_owned(),
            default_mono_font().to_owned(),
            "Cascadia Mono".to_owned(),
            "PingFang SC".to_owned(),
            "   ".to_owned(),
        ];
        let filtered = filter_monospace_fonts(&input);
        assert_eq!(
            filtered.first().map(String::as_str),
            Some(default_mono_font())
        );
        assert!(filtered.contains(&"Fira Code".to_owned()));
        assert!(filtered.contains(&"Cascadia Mono".to_owned()));
        assert!(!filtered.iter().any(|f| f.contains("Helvetica")));
        assert!(!filtered.iter().any(|f| f.starts_with('.')));
        assert_eq!(
            filtered
                .iter()
                .filter(|f| f.eq_ignore_ascii_case("Fira Code"))
                .count(),
            1
        );
    }

    #[test]
    fn apply_code_style_updates_global_atomics_and_revision() {
        let _guard = crate::code_style::test_lock();
        let base_rev = style_revision();
        let snap = CodeStyleSnapshot {
            font_size: 16,
            font_weight: 500,
            line_height: CodeLineHeight::Relaxed,
            font_family: "Fira Code".to_owned(),
            tab_size: 2,
            show_whitespace: true,
            editor_soft_wrap: true,
            editor_show_line_numbers: false,
            editor_show_git_markers: false,
            editor_show_inline_blame: true,
        };
        apply_code_style(&snap);
        assert_eq!(font_size(), 16);
        assert_eq!(font_weight(), 500);
        assert_eq!(line_height(), CodeLineHeight::Relaxed);
        assert_eq!(font_family(), "Fira Code");
        assert_eq!(tab_size(), 2);
        assert!(show_whitespace());
        assert!(editor_soft_wrap());
        assert!(!editor_show_line_numbers());
        assert!(!editor_show_git_markers());
        assert!(editor_show_inline_blame());
        assert!(style_revision() > base_rev);
        assert!((row_height_px() - 28.0).abs() < 0.1);

        // 仅切换空白字符显示不触发排版代次递增。
        let rev_after_snap = style_revision();
        let mut ws_only = snap.clone();
        ws_only.show_whitespace = false;
        apply_code_style(&ws_only);
        assert!(!show_whitespace());
        assert_eq!(style_revision(), rev_after_snap);

        // 恢复默认状态，避免污染同进程其他测试。
        apply_code_style(&CodeStyleSnapshot::default());
        assert_eq!(font_size(), DEFAULT_CODE_FONT_SIZE);
        assert_eq!(font_family(), default_mono_font());
    }
}
