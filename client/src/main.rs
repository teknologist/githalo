#![cfg_attr(windows, windows_subsystem = "windows")]

mod ui;

use githalo::i18n::{self, AppPreferences, tr};
use githalo::theme::{self, ThemePreference};
use gpui::{
    AppContext as _, QuitMode, TitlebarOptions, WindowAppearance, WindowBounds, WindowOptions,
    point, px, size,
};

use ui::DesktopView;

fn main() {
    let prefs = AppPreferences::load(&AppPreferences::default_path());
    i18n::apply_preference(prefs.language);
    theme::apply_preference(prefs.theme);
    theme::set_accent(prefs.accent_color);
    githalo::git_env::apply_settings(&githalo::git_env::GitBinarySettings::from_preferences(
        &prefs,
    ));
    githalo::code_style::apply_code_style(&prefs.code_style_snapshot());

    let initial_appearance = match prefs.theme {
        ThemePreference::System => std::env::var("GITHALO_THEME")
            .ok()
            .and_then(|raw| theme::parse_theme_hint(&raw))
            .map(|mode| match mode {
                theme::ThemeMode::Dark => WindowAppearance::Dark,
                theme::ThemeMode::Light => WindowAppearance::Light,
            }),
        ThemePreference::Dark => Some(WindowAppearance::Dark),
        ThemePreference::Light => Some(WindowAppearance::Light),
    };

    // `githalo <folder>`: open (add + select) the repository containing each folder argument.
    for arg in std::env::args_os().skip(1) {
        let path = std::path::PathBuf::from(arg);
        if path.exists() {
            ui::request_open_path(std::path::absolute(&path).unwrap_or(path));
        }
    }

    let app = gpui_platform::application().with_quit_mode(QuitMode::LastWindowClosed);
    // macOS delivers folders opened via Finder / `open -a GitHalo <dir>` as file:// URLs,
    // also to an already running instance.
    app.on_open_urls(|urls| {
        for url in urls {
            if let Some(path) = ui::file_url_to_path(&url) {
                ui::request_open_path(path);
            }
        }
    });
    app.run(move |cx| {
        cx.set_window_appearance(initial_appearance);
        ui::bind_keys(cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(1320.), px(810.)), cx)),
            window_min_size: Some(size(px(740.), px(460.))),
            titlebar: Some(TitlebarOptions {
                title: Some("GitHalo".into()),
                appears_transparent: cfg!(target_os = "macos"),
                traffic_light_position: cfg!(target_os = "macos").then(|| point(px(12.), px(13.))),
            }),
            app_owns_titlebar_drag: cfg!(target_os = "macos"),
            ..Default::default()
        };

        if let Err(error) = cx.open_window(options, |window, cx| {
            cx.new(|cx| DesktopView::new(window, cx))
        }) {
            let message = format!(
                "{}: {error:#}",
                tr("无法打开 GitHalo 窗口", "Failed to open GitHalo window")
            );
            #[cfg(windows)]
            githalo::platform::show_startup_error(&message);
            eprintln!("{message}");
            std::process::exit(1);
        }

        cx.activate(true);
    });
}
