//! Application appearance theme state (Dark / Light / Follow System).
//!
//! By default GitHalo follows the host OS appearance (`ThemePreference::System`).
//! The resolved [`ThemeMode`] is stored in an atomic global so UI components,
//! canvas painters, and the `syntect` highlighter can query it lock-free.

#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

/// Cached OS appearance (0 = unset, 1 = Dark, 2 = Light) to avoid spawning `defaults` on every frame.
static CACHED_SYSTEM_THEME: AtomicU8 = AtomicU8::new(0);
static SYSTEM_THEME_ENV_ONCE: OnceLock<()> = OnceLock::new();

/// Updates the cached OS appearance (called when GPUI observes an OS appearance change).
pub fn set_cached_system_theme(mode: ThemeMode) {
    let encoded = match mode {
        ThemeMode::Dark => 1,
        ThemeMode::Light => 2,
    };
    CACHED_SYSTEM_THEME.store(encoded, Ordering::Relaxed);
}

/// Active resolved appearance mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ThemeMode {
    Dark = 0,
    Light = 1,
}

/// User-selected theme preference persisted in `preferences.ini`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThemePreference {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn from_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::System,
        }
    }

    pub fn resolve(self) -> ThemeMode {
        match self {
            Self::System => detect_system_theme(),
            Self::Dark => ThemeMode::Dark,
            Self::Light => ThemeMode::Light,
        }
    }
}

static ACTIVE_THEME: AtomicU8 = AtomicU8::new(ThemeMode::Dark as u8);

/// Return the currently active resolved theme mode.
#[inline]
pub fn current_theme() -> ThemeMode {
    match ACTIVE_THEME.load(Ordering::Relaxed) {
        1 => ThemeMode::Light,
        _ => ThemeMode::Dark,
    }
}

/// Return `true` when the active appearance is light mode.
#[inline]
pub fn is_light() -> bool {
    current_theme() == ThemeMode::Light
}

/// Set the active resolved theme mode immediately.
#[inline]
pub fn set_theme(mode: ThemeMode) {
    ACTIVE_THEME.store(mode as u8, Ordering::Relaxed);
}

/// Resolve and activate the theme mode for a given user preference.
pub fn apply_preference(preference: ThemePreference) -> ThemeMode {
    let mode = preference.resolve();
    set_theme(mode);
    mode
}

/// Detect the operating system appearance using a cached baseline so UI rendering never spawns
/// a subprocess per frame.
///
/// Honors `GITHALO_THEME=dark|light` when set (useful for testing and screenshots).
/// On macOS, queries `defaults read -g AppleInterfaceStyle` once and caches the result,
/// which can also be updated live via [`set_cached_system_theme`].
pub fn detect_system_theme() -> ThemeMode {
    if let Ok(explicit) = std::env::var("GITHALO_THEME")
        && let Some(mode) = parse_theme_hint(&explicit)
    {
        return mode;
    }

    match CACHED_SYSTEM_THEME.load(Ordering::Relaxed) {
        1 => return ThemeMode::Dark,
        2 => return ThemeMode::Light,
        _ => {}
    }

    SYSTEM_THEME_ENV_ONCE.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let detected = detect_macos_interface_style();
        #[cfg(not(target_os = "macos"))]
        let detected = ThemeMode::Dark;
        set_cached_system_theme(detected);
    });
    match CACHED_SYSTEM_THEME.load(Ordering::Relaxed) {
        2 => ThemeMode::Light,
        _ => ThemeMode::Dark,
    }
}

/// Parse an explicit theme hint (`dark` / `light`).
pub fn parse_theme_hint(raw: &str) -> Option<ThemeMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        _ => None,
    }
}

/// Parse the stdout of `defaults read -g AppleInterfaceStyle` (with exit success flag).
///
/// On macOS, `AppleInterfaceStyle` is `"Dark"` in Dark Mode and absent (non-zero exit) in Light Mode.
pub fn parse_macos_interface_style(succeeded: bool, stdout: &str) -> ThemeMode {
    if succeeded && stdout.trim().eq_ignore_ascii_case("dark") {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_interface_style() -> ThemeMode {
    match Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
    {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_macos_interface_style(output.status.success(), &stdout)
        }
        Err(_) => ThemeMode::Dark,
    }
}

pub const DEFAULT_ACCENT_DARK_RGB: u32 = 0x5ed6be;
pub const DEFAULT_ACCENT_LIGHT_RGB: u32 = 0x0d9480;

const ACCENT_DEFAULT_SENTINEL: u32 = u32::MAX;
static ACTIVE_ACCENT: AtomicU32 = AtomicU32::new(ACCENT_DEFAULT_SENTINEL);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AccentColor {
    #[default]
    Default,
    Custom(u32),
}

impl AccentColor {
    pub fn custom(rgb: u32) -> Self {
        Self::Custom(rgb & 0x00ff_ffff)
    }

    pub fn as_key(self) -> String {
        match self {
            Self::Default => "default".to_owned(),
            Self::Custom(rgb) => format!("#{:06x}", rgb & 0x00ff_ffff),
        }
    }

    pub fn from_key(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            return Self::Default;
        }
        parse_hex_rgb(trimmed).map_or(Self::Default, Self::Custom)
    }

    pub fn display_rgb(self, mode: ThemeMode) -> u32 {
        match self {
            Self::Default => match mode {
                ThemeMode::Dark => DEFAULT_ACCENT_DARK_RGB,
                ThemeMode::Light => DEFAULT_ACCENT_LIGHT_RGB,
            },
            Self::Custom(rgb) => rgb & 0x00ff_ffff,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccentPreset {
    pub color: AccentColor,
    pub swatch_rgb: u32,
    pub name_zh: &'static str,
    pub name_en: &'static str,
}

pub const ACCENT_PRESETS: [AccentPreset; 9] = [
    AccentPreset {
        color: AccentColor::Default,
        swatch_rgb: 0x16a394,
        name_zh: "默认青绿",
        name_en: "Teal (Default)",
    },
    AccentPreset {
        color: AccentColor::Custom(0x0ea5e9),
        swatch_rgb: 0x0ea5e9,
        name_zh: "天青蓝",
        name_en: "Sky",
    },
    AccentPreset {
        color: AccentColor::Custom(0x3b82f6),
        swatch_rgb: 0x3b82f6,
        name_zh: "钴蓝",
        name_en: "Blue",
    },
    AccentPreset {
        color: AccentColor::Custom(0x6366f1),
        swatch_rgb: 0x6366f1,
        name_zh: "靛青",
        name_en: "Indigo",
    },
    AccentPreset {
        color: AccentColor::Custom(0x8b5cf6),
        swatch_rgb: 0x8b5cf6,
        name_zh: "紫罗兰",
        name_en: "Violet",
    },
    AccentPreset {
        color: AccentColor::Custom(0xe11d48),
        swatch_rgb: 0xe11d48,
        name_zh: "玫瑰红",
        name_en: "Rose",
    },
    AccentPreset {
        color: AccentColor::Custom(0xf97316),
        swatch_rgb: 0xf97316,
        name_zh: "珊瑚橙",
        name_en: "Orange",
    },
    AccentPreset {
        color: AccentColor::Custom(0xeab308),
        swatch_rgb: 0xeab308,
        name_zh: "琥珀金",
        name_en: "Amber",
    },
    AccentPreset {
        color: AccentColor::Custom(0x22c55e),
        swatch_rgb: 0x22c55e,
        name_zh: "翠绿",
        name_en: "Emerald",
    },
];

#[inline]
pub fn current_accent() -> AccentColor {
    let raw = ACTIVE_ACCENT.load(Ordering::Relaxed);
    if raw == ACCENT_DEFAULT_SENTINEL {
        AccentColor::Default
    } else {
        AccentColor::Custom(raw & 0x00ff_ffff)
    }
}

#[inline]
pub fn set_accent(accent: AccentColor) {
    let encoded = match accent {
        AccentColor::Default => ACCENT_DEFAULT_SENTINEL,
        AccentColor::Custom(rgb) => rgb & 0x00ff_ffff,
    };
    ACTIVE_ACCENT.store(encoded, Ordering::Relaxed);
}

pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok().map(|v| v & 0x00ff_ffff),
        3 => {
            let mut out = 0u32;
            for byte in hex.bytes() {
                let nibble = (byte as char).to_digit(16)?;
                out = (out << 8) | (nibble * 17);
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00ff_ffff)
}

pub fn rgb_to_hsv(rgb: u32) -> (f32, f32, f32) {
    let (r, g, b) = unpack_rgb_f32(rgb);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let v = max;
    let s = if max <= 1e-6 { 0.0 } else { delta / max };
    let h = if delta <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        let mut deg = 60.0 * ((g - b) / delta);
        if deg < 0.0 {
            deg += 360.0;
        }
        deg
    } else if (max - g).abs() <= 1e-6 {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), v.clamp(0.0, 1.0))
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> u32 {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let sector = h / 60.0;
    let x = c * (1.0 - ((sector % 2.0) - 1.0).abs());
    let (r1, g1, b1) = if sector < 1.0 {
        (c, x, 0.0)
    } else if sector < 2.0 {
        (x, c, 0.0)
    } else if sector < 3.0 {
        (0.0, c, x)
    } else if sector < 4.0 {
        (0.0, x, c)
    } else if sector < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = v - c;
    pack_rgb_f32(r1 + m, g1 + m, b1 + m)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccentTokens {
    pub brand: u32,
    pub brand_text: u32,
    pub brand_bg: u32,
    pub brand_border: u32,
    pub brand_fg: u32,
    pub active: u32,
    pub active_border: u32,
    pub primary_bg: u32,
    pub primary_hover: u32,
    pub primary_border: u32,
    pub primary_text: u32,
    pub editor_selection_bg: u32,
    pub check_checked_bg: u32,
    pub check_checked_border: u32,
    pub check_checked_fg: u32,
    pub badge_repos_active_bg: u32,
    pub md_code_inline_fg: u32,
    pub graph_primary: u32,
}

pub fn relative_luminance(rgb: u32) -> f32 {
    let (r, g, b) = unpack_rgb_f32(rgb);
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

pub fn contrast_ratio(a: u32, b: u32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

pub fn best_contrast_fg(bg: u32, light_fg: u32, dark_fg: u32) -> u32 {
    if contrast_ratio(bg, light_fg) >= contrast_ratio(bg, dark_fg) {
        light_fg
    } else {
        dark_fg
    }
}

pub fn derive_accent_tokens(seed_rgb: u32, mode: ThemeMode) -> AccentTokens {
    let (sl, sc, sh) = rgb_to_oklch(seed_rgb);
    let neutral = sc < 0.015;
    let hue = if neutral { 4.5 } else { sh };

    match mode {
        ThemeMode::Dark => derive_dark_tokens(sl, sc, hue, neutral),
        ThemeMode::Light => derive_light_tokens(sl, sc, hue, neutral),
    }
}

fn derive_dark_tokens(sl: f32, sc: f32, sh: f32, neutral: bool) -> AccentTokens {
    const PANEL: u32 = 0x1b1c20;
    const SUB_PANEL: u32 = 0x16171b;
    const MD_CODE_BG: u32 = 0x262b36;
    const LIGHT_FG: u32 = 0xffffff;
    const DARK_FG: u32 = 0x0f1316;

    let mut brand_l = sl.clamp(0.70, 0.85);
    let brand_c = if neutral { 0.0 } else { sc.min(0.20) };
    let mut brand = oklch_to_rgb(brand_l, brand_c, sh);
    while contrast_ratio(brand, PANEL) < 4.5 && brand_l < 0.94 {
        brand_l = (brand_l + 0.02).min(0.94);
        brand = oklch_to_rgb(brand_l, brand_c, sh);
    }
    let brand_fg = ensure_fg_contrast(&mut brand, brand_l, brand_c, sh, LIGHT_FG, DARK_FG, 4.5);

    let tint_src = if neutral {
        0x8e939e
    } else {
        oklch_to_rgb(0.62, sc.min(0.18), sh)
    };
    let brand_bg = mix_srgb(SUB_PANEL, tint_src, 0.16);
    let active = mix_srgb(PANEL, tint_src, 0.16);
    let editor_selection_bg = mix_srgb(PANEL, tint_src, 0.22);
    let badge_repos_active_bg = mix_srgb(PANEL, tint_src, 0.24);
    let brand_border = mix_srgb(PANEL, tint_src, 0.42);
    let active_border = mix_srgb(PANEL, tint_src, 0.48);

    let mut text_l = (brand_l + 0.07).clamp(0.78, 0.91);
    let text_c = if neutral { 0.0 } else { sc.min(0.14) };
    let mut brand_text = oklch_to_rgb(text_l, text_c, sh);
    while (contrast_ratio(brand_text, brand_bg) < 5.5 || contrast_ratio(brand_text, PANEL) < 6.0)
        && text_l < 0.96
    {
        text_l = (text_l + 0.02).min(0.96);
        brand_text = oklch_to_rgb(text_l, text_c, sh);
    }

    let mut md_l = text_l;
    let mut md_code_inline_fg = brand_text;
    while contrast_ratio(md_code_inline_fg, MD_CODE_BG) < 4.8 && md_l < 0.97 {
        md_l = (md_l + 0.02).min(0.97);
        md_code_inline_fg = oklch_to_rgb(md_l, text_c, sh);
    }

    let (primary_bg, primary_hover, primary_border, primary_text) =
        derive_primary_button(sl, sc, sh, neutral, ThemeMode::Dark, LIGHT_FG, DARK_FG);

    AccentTokens {
        brand,
        brand_text,
        brand_bg,
        brand_border,
        brand_fg,
        active,
        active_border,
        primary_bg,
        primary_hover,
        primary_border,
        primary_text,
        editor_selection_bg,
        check_checked_bg: primary_bg,
        check_checked_border: primary_border,
        check_checked_fg: primary_text,
        badge_repos_active_bg,
        md_code_inline_fg,
        graph_primary: brand,
    }
}

fn derive_light_tokens(sl: f32, sc: f32, sh: f32, neutral: bool) -> AccentTokens {
    const PANEL: u32 = 0xffffff;
    const MD_CODE_BG: u32 = 0xedf2f7;
    const LIGHT_FG: u32 = 0xffffff;
    const DARK_FG: u32 = 0x0f1316;

    let mut brand_l = sl.clamp(0.44, 0.62);
    let brand_c = if neutral { 0.0 } else { sc.min(0.22) };
    let mut brand = oklch_to_rgb(brand_l, brand_c, sh);
    while contrast_ratio(brand, PANEL) < 3.3 && brand_l > 0.25 {
        brand_l = (brand_l - 0.015).max(0.25);
        brand = oklch_to_rgb(brand_l, brand_c, sh);
    }
    let brand_fg = ensure_fg_contrast(&mut brand, brand_l, brand_c, sh, LIGHT_FG, DARK_FG, 4.5);

    let tint_src = if neutral {
        0x7c8594
    } else {
        oklch_to_rgb(0.58, sc.min(0.20), sh)
    };
    let brand_bg = mix_srgb(PANEL, tint_src, 0.11);
    let active = mix_srgb(PANEL, tint_src, 0.12);
    let badge_repos_active_bg = mix_srgb(PANEL, tint_src, 0.19);
    let editor_selection_bg = mix_srgb(PANEL, tint_src, 0.21);
    let brand_border = mix_srgb(PANEL, tint_src, 0.38);
    let active_border = mix_srgb(PANEL, tint_src, 0.45);

    let mut text_l = (brand_l - 0.08).clamp(0.32, 0.54);
    let text_c = if neutral { 0.0 } else { sc.min(0.20) };
    let mut brand_text = oklch_to_rgb(text_l, text_c, sh);
    while (contrast_ratio(brand_text, brand_bg) < 4.8 || contrast_ratio(brand_text, PANEL) < 5.0)
        && text_l > 0.18
    {
        text_l = (text_l - 0.015).max(0.18);
        brand_text = oklch_to_rgb(text_l, text_c, sh);
    }

    let mut md_l = text_l;
    let mut md_code_inline_fg = brand_text;
    while contrast_ratio(md_code_inline_fg, MD_CODE_BG) < 4.8 && md_l > 0.18 {
        md_l = (md_l - 0.015).max(0.18);
        md_code_inline_fg = oklch_to_rgb(md_l, text_c, sh);
    }

    let (primary_bg, primary_hover, primary_border, primary_text) =
        derive_primary_button(sl, sc, sh, neutral, ThemeMode::Light, LIGHT_FG, DARK_FG);

    AccentTokens {
        brand,
        brand_text,
        brand_bg,
        brand_border,
        brand_fg,
        active,
        active_border,
        primary_bg,
        primary_hover,
        primary_border,
        primary_text,
        editor_selection_bg,
        check_checked_bg: primary_bg,
        check_checked_border: primary_border,
        check_checked_fg: primary_text,
        badge_repos_active_bg,
        md_code_inline_fg,
        graph_primary: brand,
    }
}

fn derive_primary_button(
    sl: f32,
    sc: f32,
    sh: f32,
    neutral: bool,
    mode: ThemeMode,
    light_fg: u32,
    dark_fg: u32,
) -> (u32, u32, u32, u32) {
    let btn_c = if neutral { 0.0 } else { sc };
    let mut btn_l = match mode {
        ThemeMode::Dark => sl.clamp(0.42, 0.86),
        ThemeMode::Light => sl.clamp(0.36, 0.84),
    };
    let mut bg = oklch_to_rgb(btn_l, btn_c, sh);
    let c_light = contrast_ratio(bg, light_fg);
    let use_light_fg = sl < 0.69 || c_light >= 4.5;
    let fg = if use_light_fg { light_fg } else { dark_fg };

    if use_light_fg {
        while contrast_ratio(bg, fg) < 5.0 && btn_l > 0.24 {
            btn_l = (btn_l - 0.015).max(0.24);
            bg = oklch_to_rgb(btn_l, btn_c, sh);
        }
    } else {
        while contrast_ratio(bg, fg) < 5.0 && btn_l < 0.90 {
            btn_l = (btn_l + 0.015).min(0.90);
            bg = oklch_to_rgb(btn_l, btn_c, sh);
        }
    }

    let mut hover_l = match (mode, use_light_fg) {
        (ThemeMode::Dark, true) => (btn_l + 0.045).min(0.60),
        (ThemeMode::Dark, false) => {
            if btn_l > 0.84 {
                (btn_l - 0.05).max(0.68)
            } else {
                (btn_l + 0.045).min(0.92)
            }
        }
        (ThemeMode::Light, true) => (btn_l - 0.05).max(0.22),
        (ThemeMode::Light, false) => (btn_l - 0.05).max(0.68),
    };
    let mut hover = oklch_to_rgb(hover_l, btn_c, sh);
    while contrast_ratio(hover, fg) < 4.5 {
        if use_light_fg {
            if hover_l <= 0.20 {
                break;
            }
            hover_l = (hover_l - 0.015).max(0.20);
        } else {
            if hover_l >= 0.94 {
                break;
            }
            hover_l = (hover_l + 0.015).min(0.94);
        }
        hover = oklch_to_rgb(hover_l, btn_c, sh);
    }

    let border_l = match (mode, use_light_fg) {
        (ThemeMode::Dark, true) => (btn_l + 0.12).min(0.84),
        (ThemeMode::Dark, false) => (btn_l - 0.14).max(0.32),
        (ThemeMode::Light, true) => (btn_l - 0.08).max(0.20),
        (ThemeMode::Light, false) => (btn_l - 0.16).max(0.34),
    };
    let border = oklch_to_rgb(border_l, btn_c.min(0.22), sh);

    (bg, hover, border, fg)
}

fn ensure_fg_contrast(
    bg: &mut u32,
    mut l: f32,
    c: f32,
    h: f32,
    light_fg: u32,
    dark_fg: u32,
    min_ratio: f32,
) -> u32 {
    let cl = contrast_ratio(*bg, light_fg);
    let cd = contrast_ratio(*bg, dark_fg);
    if cl >= cd {
        while contrast_ratio(*bg, light_fg) < min_ratio && l > 0.22 {
            l = (l - 0.015).max(0.22);
            *bg = oklch_to_rgb(l, c, h);
        }
        light_fg
    } else {
        while contrast_ratio(*bg, dark_fg) < min_ratio && l < 0.94 {
            l = (l + 0.015).min(0.94);
            *bg = oklch_to_rgb(l, c, h);
        }
        dark_fg
    }
}

fn unpack_rgb_f32(rgb: u32) -> (f32, f32, f32) {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    (r, g, b)
}

fn pack_rgb_f32(r: f32, g: f32, b: f32) -> u32 {
    let r = (r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

fn mix_srgb(base: u32, tint: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let (br, bg, bb) = unpack_rgb_f32(base);
    let (tr, tg, tb) = unpack_rgb_f32(tint);
    pack_rgb_f32(br + (tr - br) * t, bg + (tg - bg) * t, bb + (tb - bb) * t)
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn rgb_to_oklch(rgb: u32) -> (f32, f32, f32) {
    let (sr, sg, sb) = unpack_rgb_f32(rgb);
    let r = f64::from(srgb_to_linear(sr));
    let g = f64::from(srgb_to_linear(sg));
    let b = f64::from(srgb_to_linear(sb));

    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;

    let l_ = l.max(0.0).cbrt();
    let m_ = m.max(0.0).cbrt();
    let s_ = s.max(0.0).cbrt();

    let big_l = 0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_;
    let a = 1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_;
    let b_ = 0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_;

    let c = (a * a + b_ * b_).sqrt();
    let h = b_.atan2(a);
    (big_l as f32, c as f32, h as f32)
}

fn oklab_to_linear_srgb(big_l: f32, a: f32, b_: f32) -> (f32, f32, f32) {
    let big_l = f64::from(big_l);
    let a = f64::from(a);
    let b_ = f64::from(b_);

    let l_ = big_l + 0.3963377774 * a + 0.2158037573 * b_;
    let m_ = big_l - 0.1055613458 * a - 0.0638541728 * b_;
    let s_ = big_l - 0.0894841775 * a - 1.2914855480 * b_;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    let r = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
    let g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
    let b = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s;
    (r as f32, g as f32, b as f32)
}

fn in_srgb_gamut(r: f32, g: f32, b: f32) -> bool {
    const EPS: f32 = 1e-4;
    let range = -EPS..=1.0 + EPS;
    range.contains(&r) && range.contains(&g) && range.contains(&b)
}

fn oklch_to_rgb(big_l: f32, c: f32, h: f32) -> u32 {
    let big_l = big_l.clamp(0.0, 1.0);
    let c = c.max(0.0);
    let (sin_h, cos_h) = h.sin_cos();

    let (r, g, b) = oklab_to_linear_srgb(big_l, c * cos_h, c * sin_h);
    let (lr, lg, lb) = if in_srgb_gamut(r, g, b) {
        (r, g, b)
    } else {
        let mut lo = 0.0f32;
        let mut hi = c;
        for _ in 0..16 {
            let mid = 0.5 * (lo + hi);
            let (mr, mg, mb) = oklab_to_linear_srgb(big_l, mid * cos_h, mid * sin_h);
            if in_srgb_gamut(mr, mg, mb) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        oklab_to_linear_srgb(big_l, lo * cos_h, lo * sin_h)
    };

    pack_rgb_f32(linear_to_srgb(lr), linear_to_srgb(lg), linear_to_srgb(lb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_preference_keys_round_trip() {
        assert_eq!(ThemePreference::default(), ThemePreference::System);
        assert_eq!(ThemePreference::from_key("system"), ThemePreference::System);
        assert_eq!(ThemePreference::from_key("dark"), ThemePreference::Dark);
        assert_eq!(ThemePreference::from_key("LIGHT"), ThemePreference::Light);
        assert_eq!(
            ThemePreference::from_key("unknown"),
            ThemePreference::System
        );
        assert_eq!(ThemePreference::System.as_key(), "system");
        assert_eq!(ThemePreference::Dark.as_key(), "dark");
        assert_eq!(ThemePreference::Light.as_key(), "light");
    }

    #[test]
    fn macos_interface_style_parses_dark_and_light() {
        assert_eq!(parse_macos_interface_style(true, "Dark\n"), ThemeMode::Dark);
        assert_eq!(parse_macos_interface_style(true, "dark"), ThemeMode::Dark);
        assert_eq!(parse_macos_interface_style(false, ""), ThemeMode::Light);
        assert_eq!(parse_macos_interface_style(true, ""), ThemeMode::Light);
    }

    #[test]
    fn theme_hint_parses_explicit_values() {
        assert_eq!(parse_theme_hint("dark"), Some(ThemeMode::Dark));
        assert_eq!(parse_theme_hint("Light"), Some(ThemeMode::Light));
        assert_eq!(parse_theme_hint("auto"), None);
    }

    #[test]
    fn accent_color_keys_and_hex_round_trip() {
        assert_eq!(AccentColor::default(), AccentColor::Default);
        assert_eq!(AccentColor::Default.as_key(), "default");
        assert_eq!(AccentColor::from_key("default"), AccentColor::Default);
        assert_eq!(AccentColor::from_key(""), AccentColor::Default);
        assert_eq!(AccentColor::from_key("not-a-color"), AccentColor::Default);
        assert_eq!(
            AccentColor::from_key("#7c3aed"),
            AccentColor::Custom(0x7c3aed)
        );
        assert_eq!(
            AccentColor::from_key("7C3AED"),
            AccentColor::Custom(0x7c3aed)
        );
        assert_eq!(AccentColor::from_key("#f80"), AccentColor::Custom(0xff8800));
        assert_eq!(AccentColor::Custom(0x7c3aed).as_key(), "#7c3aed");
        assert_eq!(format_hex_rgb(0x0d9480), "#0D9480");
        assert_eq!(parse_hex_rgb("#12345"), None);
        assert_eq!(parse_hex_rgb("#gggggg"), None);
    }

    #[test]
    fn rgb_hsv_round_trips_accurately() {
        let samples = [
            0x000000, 0xffffff, 0x808080, 0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0x00ffff,
            0xff00ff, 0x5ed6be, 0x0d9480, 0x7c3aed, 0xf97316, 0xe11d48, 0x1e3a8a,
        ];
        for rgb in samples {
            let (h, s, v) = rgb_to_hsv(rgb);
            let back = hsv_to_rgb(h, s, v);
            let dr = (((rgb >> 16) & 0xff) as i32 - ((back >> 16) & 0xff) as i32).abs();
            let dg = (((rgb >> 8) & 0xff) as i32 - ((back >> 8) & 0xff) as i32).abs();
            let db = ((rgb & 0xff) as i32 - (back & 0xff) as i32).abs();
            assert!(
                dr <= 1 && dg <= 1 && db <= 1,
                "RGB #{rgb:06x} -> HSV({h:.2}, {s:.3}, {v:.3}) -> #{back:06x}"
            );
        }
    }

    #[test]
    fn derived_accent_tokens_meet_contrast_invariants_across_full_color_space() {
        let mut seeds = vec![
            0x000000, 0xffffff, 0x808080, 0x222222, 0xe5e5e5, 0xff0000, 0x00ff00, 0x0000ff,
            0xffff00, 0x00ffff, 0xff00ff, 0x5ed6be, 0x0d9480, 0xfacc15, 0x1e1b4b, 0xf9a8d4,
        ];
        for h_step in 0..24 {
            let h = h_step as f32 * 15.0;
            for &s in &[0.15, 0.55, 1.0] {
                for &v in &[0.25, 0.65, 1.0] {
                    seeds.push(hsv_to_rgb(h, s, v));
                }
            }
        }
        for preset in ACCENT_PRESETS {
            seeds.push(preset.swatch_rgb);
        }

        for seed in seeds {
            let dark = derive_accent_tokens(seed, ThemeMode::Dark);
            assert!(
                contrast_ratio(dark.primary_text, dark.primary_bg) >= 4.5,
                "dark primary_text/primary_bg failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(dark.primary_text, dark.primary_hover) >= 4.5,
                "dark primary_text/primary_hover failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(dark.brand_fg, dark.brand) >= 4.5,
                "dark brand_fg/brand failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(dark.brand, 0x1b1c20) >= 4.5,
                "dark brand/panel failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(dark.brand_text, dark.brand_bg) >= 5.5,
                "dark brand_text/brand_bg failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(dark.md_code_inline_fg, 0x262b36) >= 4.5,
                "dark md_code_inline_fg failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(0xe7e9ed, dark.active) >= 8.0,
                "dark text/active failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(0xe7e9ed, dark.editor_selection_bg) >= 6.5,
                "dark text/editor_selection_bg failed for #{seed:06x}"
            );

            let light = derive_accent_tokens(seed, ThemeMode::Light);
            assert!(
                contrast_ratio(light.primary_text, light.primary_bg) >= 4.5,
                "light primary_text/primary_bg failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(light.primary_text, light.primary_hover) >= 4.5,
                "light primary_text/primary_hover failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(light.brand_fg, light.brand) >= 4.5,
                "light brand_fg/brand failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(light.brand, 0xffffff) >= 3.0,
                "light brand/panel failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(light.brand_text, light.brand_bg) >= 4.5,
                "light brand_text/brand_bg failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(light.md_code_inline_fg, 0xedf2f7) >= 4.5,
                "light md_code_inline_fg failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(0x171c26, light.active) >= 10.0,
                "light text/active failed for #{seed:06x}"
            );
            assert!(
                contrast_ratio(0x171c26, light.editor_selection_bg) >= 8.0,
                "light text/editor_selection_bg failed for #{seed:06x}"
            );
        }

        for &rich_seed in &[0x3b82f6, 0x6366f1, 0x8b5cf6, 0xe11d48, 0x0ea5e9] {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let tokens = derive_accent_tokens(rich_seed, mode);
                assert_eq!(
                    tokens.primary_text, 0xffffff,
                    "rich seed #{rich_seed:06x} in {mode:?} should use white primary text"
                );
            }
        }
        for &bright_seed in &[0xf97316, 0xeab308, 0xfacc15, 0xedff00] {
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                let tokens = derive_accent_tokens(bright_seed, mode);
                assert_eq!(
                    tokens.primary_text, 0x0f1316,
                    "bright seed #{bright_seed:06x} in {mode:?} should use dark primary text"
                );
            }
        }
    }
}
