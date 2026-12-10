//! 应用内更新交互逻辑、右下角通知卡片、状态栏进度胶囊与更新弹窗 UI。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use githalo::i18n::{is_zh, tr};
use githalo::updater::{
    AUTO_CHECK_INTERVAL_SECS, CheckUpdateOutcome, DownloadProgress, DownloadStage, InstallAction,
    PreparedUpdate, RELEASES_PAGE_URL, ReleaseInfo, apply_prepared_update_and_relaunch,
    check_latest_release, download_and_prepare_update, format_bytes, now_epoch_secs,
    should_auto_check,
};
use gpui::{
    AnyElement, Context, Div, FontWeight, MouseButton, Role, Window, div, prelude::*, px, rgb,
};

use super::DesktopView;
use super::components::*;
use super::overlay::Dialog;

#[derive(Clone, Debug, Default)]
pub(super) enum AppUpdateState {
    #[default]
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate {
        version: String,
    },
    Available {
        release: ReleaseInfo,
    },
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
        percent: Option<u8>,
        stage: DownloadStage,
        cancel: Arc<AtomicBool>,
    },
    ReadyToRestart {
        prepared: PreparedUpdate,
    },
    Error {
        message: String,
        release: Option<ReleaseInfo>,
    },
}

impl DesktopView {
    /// 启动或重启后台自动更新巡检循环：
    /// 每次启动（或重新开启开关）延迟 4 秒后静默检测一次，随后运行期间每 1 小时按冷却期轮询。
    pub(super) fn restart_auto_update_loop(
        &mut self,
        check_on_start: bool,
        cx: &mut Context<Self>,
    ) {
        self.auto_update_generation = self.auto_update_generation.wrapping_add(1);
        let generation = self.auto_update_generation;
        if !self.auto_check_updates {
            return;
        }
        cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            if check_on_start {
                let mut keep_going = false;
                let updated = view.update(cx, |view, cx| {
                    if view.auto_update_generation != generation || !view.auto_check_updates {
                        return;
                    }
                    keep_going = true;
                    if can_auto_check_in_state(&view.app_update) {
                        view.start_update_check(false, cx);
                    }
                });
                if updated.is_err() || !keep_going {
                    return;
                }
            }
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(AUTO_CHECK_INTERVAL_SECS))
                    .await;
                let mut keep_going = false;
                let updated = view.update(cx, |view, cx| {
                    if view.auto_update_generation != generation || !view.auto_check_updates {
                        return;
                    }
                    keep_going = true;
                    view.maybe_auto_check_updates(cx);
                });
                if updated.is_err() || !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// 窗口切回前台或定时巡检唤醒时按 1 小时冷却期检查更新。
    pub(super) fn maybe_auto_check_updates(&mut self, cx: &mut Context<Self>) {
        if !self.auto_check_updates || !can_auto_check_in_state(&self.app_update) {
            return;
        }
        if should_auto_check(self.last_update_check_epoch, now_epoch_secs()) {
            self.start_update_check(false, cx);
        }
    }

    /// 打开更新弹窗并触发检查（供菜单栏「检查更新…」、命令面板、设置页、状态栏图标调用）。
    pub(super) fn open_update_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let AppUpdateState::Checking { manual } = &mut self.app_update {
            *manual = true;
        }
        let should_check = matches!(
            self.app_update,
            AppUpdateState::Idle
                | AppUpdateState::UpToDate { .. }
                | AppUpdateState::Error { release: None, .. }
        );
        self.open_confirmation(Dialog::AppUpdate, window, cx);
        if should_check {
            self.start_update_check(true, cx);
        }
    }

    /// 后台发起 GitHub Releases 最新版本检查。
    pub(super) fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if matches!(
            self.app_update,
            AppUpdateState::Checking { .. } | AppUpdateState::Downloading { .. }
        ) {
            return;
        }
        self.app_update = AppUpdateState::Checking { manual };
        cx.notify();

        let current = env!("CARGO_PKG_VERSION").to_owned();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("githalo-update-check".into())
            .spawn(move || {
                let result = check_latest_release(&current);
                let _ = tx.send_blocking(result);
            })
            .ok();

        cx.spawn(async move |view, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                // 若期间已转入下载或就绪状态则丢弃旧检查结果；同时读取最新的 manual 标记。
                let AppUpdateState::Checking {
                    manual: effective_manual,
                } = view.app_update
                else {
                    return;
                };
                match result {
                    Ok(CheckUpdateOutcome::Available(release)) => {
                        view.last_update_check_epoch = now_epoch_secs();
                        // 如果用户曾手动跳过此版本且本次为后台自动检测，静默保持 Idle 不打扰。
                        if !effective_manual && view.skipped_update_version == release.version {
                            view.app_update = AppUpdateState::Idle;
                        } else {
                            view.app_update = AppUpdateState::Available { release };
                        }
                        view.save_preferences();
                    }
                    Ok(CheckUpdateOutcome::UpToDate { latest, .. }) => {
                        view.last_update_check_epoch = now_epoch_secs();
                        view.app_update = if effective_manual {
                            AppUpdateState::UpToDate { version: latest }
                        } else {
                            AppUpdateState::Idle
                        };
                        view.save_preferences();
                    }
                    Err(message) => {
                        view.app_update = if effective_manual {
                            AppUpdateState::Error {
                                message,
                                release: None,
                            }
                        } else {
                            // 后台静默检查遇断网/离线时不打扰用户
                            AppUpdateState::Idle
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 开始后台下载并校验新版本安装包。
    pub(super) fn start_update_download(&mut self, release: ReleaseInfo, cx: &mut Context<Self>) {
        if matches!(self.app_update, AppUpdateState::Downloading { .. }) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.app_update = AppUpdateState::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: release.asset_size,
            percent: Some(0),
            stage: DownloadStage::Downloading,
            cancel: cancel.clone(),
        };
        cx.notify();

        enum DownloadMsg {
            Progress(DownloadProgress),
            Done(Box<Result<PreparedUpdate, String>>),
        }

        let (tx, rx) = async_channel::unbounded();
        let release_for_thread = release.clone();
        let cancel_for_thread = cancel.clone();
        std::thread::Builder::new()
            .name("githalo-update-download".into())
            .spawn(move || {
                let result = download_and_prepare_update(
                    &release_for_thread,
                    &cancel_for_thread,
                    |progress| {
                        let _ = tx.try_send(DownloadMsg::Progress(progress));
                    },
                );
                let _ = tx.send_blocking(DownloadMsg::Done(Box::new(result)));
            })
            .ok();

        cx.spawn(async move |view, cx| {
            while let Ok(msg) = rx.recv().await {
                let keep_going = view
                    .update(cx, |view, cx| match msg {
                        DownloadMsg::Progress(progress) => {
                            if let AppUpdateState::Downloading {
                                downloaded,
                                total,
                                percent,
                                stage,
                                ..
                            } = &mut view.app_update
                            {
                                *downloaded = progress.downloaded;
                                *total = progress.total;
                                *percent = progress.percent;
                                *stage = progress.stage;
                                cx.notify();
                            }
                            true
                        }
                        DownloadMsg::Done(result) => {
                            match *result {
                                Ok(prepared) => {
                                    view.app_update = AppUpdateState::ReadyToRestart { prepared };
                                }
                                Err(err) => {
                                    if cancel.load(Ordering::Relaxed) {
                                        view.app_update = AppUpdateState::Available {
                                            release: release.clone(),
                                        };
                                    } else {
                                        view.app_update = AppUpdateState::Error {
                                            message: err,
                                            release: Some(release.clone()),
                                        };
                                    }
                                }
                            }
                            cx.notify();
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        if let AppUpdateState::Downloading {
            cancel, release, ..
        } = &self.app_update
        {
            cancel.store(true, Ordering::Relaxed);
            self.app_update = AppUpdateState::Available {
                release: release.clone(),
            };
            cx.notify();
        }
    }

    pub(super) fn skip_update_version(
        &mut self,
        version: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.skipped_update_version = version;
        self.app_update = AppUpdateState::Idle;
        self.save_preferences();
        self.close_overlay(window, cx);
    }

    pub(super) fn install_prepared_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let AppUpdateState::ReadyToRestart { prepared } = &self.app_update else {
            return;
        };
        let prepared = prepared.clone();
        self.close_overlay(window, cx);
        self.app_update = AppUpdateState::Idle;
        let install = cx.background_executor().spawn(async move {
            let result = apply_prepared_update_and_relaunch(&prepared);
            (prepared.release, result)
        });
        cx.spawn(async move |view, cx| {
            let (release, result) = install.await;
            let _ = view.update(cx, |view, cx| {
                match result {
                    Ok(InstallAction::RestartNow) => cx.quit(),
                    Ok(InstallAction::OpenedInstaller) => {
                        view.notice = Some(
                            if cfg!(windows) {
                                tr(
                                    "请将更新包解压到新文件夹，再运行 GitHalo.exe。",
                                    "Extract the update to a new folder, then run GitHalo.exe.",
                                )
                            } else {
                                tr("已打开新版本安装包。", "The update package is open.")
                            }
                            .to_owned(),
                        );
                    }
                    Err(message) => {
                        view.notice = Some(message.clone());
                        view.app_update = AppUpdateState::Error {
                            message,
                            release: Some(release),
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn has_update_notice(&self) -> bool {
        matches!(
            self.app_update,
            AppUpdateState::Available { .. }
                | AppUpdateState::Downloading { .. }
                | AppUpdateState::ReadyToRestart { .. }
        )
    }

    /// Show background update progress and the install entry inside More Actions.
    pub(super) fn update_menu_label(&self) -> Option<String> {
        Some(match &self.app_update {
            AppUpdateState::Available { release } => format!(
                "{} v{}…",
                tr("发现新版本", "Update available"),
                release.version
            ),
            AppUpdateState::Downloading { percent, stage, .. } => match stage {
                DownloadStage::Downloading => percent.map_or_else(
                    || tr("正在下载更新…", "Downloading update…").to_owned(),
                    |p| format!("{} {p}%", tr("下载更新", "Downloading update")),
                ),
                DownloadStage::VerifyingChecksum => tr("校验更新…", "Verifying update…").to_owned(),
                DownloadStage::ExtractingApp => tr("解压更新…", "Extracting update…").to_owned(),
                DownloadStage::VerifyingSignature => {
                    tr("验证更新签名…", "Verifying signature…").to_owned()
                }
            },
            AppUpdateState::ReadyToRestart { prepared } => {
                let verb = if prepared.can_in_place_restart() {
                    tr("重启更新", "Restart to update")
                } else {
                    tr("安装更新", "Install update")
                };
                format!("{verb} v{}…", prepared.release.version)
            }
            _ => return None,
        })
    }

    /// 内置「软件更新」模态对话框。
    pub(super) fn app_update_dialog(&self, cx: &mut Context<Self>) -> Div {
        let current_ver = env!("CARGO_PKG_VERSION");

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::Refresh, theme().brand))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme().text))
                            .child(tr("软件更新", "Software Update")),
                    ),
            )
            .child(
                div()
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(rgb(theme().card))
                    .border_1()
                    .border_color(rgb(theme().border))
                    .font_family(crate::ui::history::mono_font())
                    .text_size(px(11.))
                    .text_color(rgb(theme().subtle))
                    .child(format!("{} v{current_ver}", tr("当前", "Current"))),
            );

        let body: Div = match &self.app_update {
            AppUpdateState::Idle | AppUpdateState::Checking { .. } => div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(
                    div()
                        .px(px(14.))
                        .py(px(18.))
                        .rounded(px(8.))
                        .bg(rgb(theme().card))
                        .border_1()
                        .border_color(rgb(theme().border))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().size(px(8.)).rounded(px(999.)).bg(rgb(theme().brand)))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(rgb(theme().text))
                                .child(tr("正在检查最新版本…", "Checking for the latest version…")),
                        ),
                )
                .child(div().flex().justify_end().child(
                    text_button("update-close-checking", tr("关闭", "Close"), false).on_click(
                        cx.listener(|view, _, window, cx| {
                            view.close_overlay(window, cx);
                        }),
                    ),
                )),
            AppUpdateState::UpToDate { version } => {
                let display_ver = if version.is_empty() {
                    current_ver
                } else {
                    version.as_str()
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(16.))
                            .rounded(px(8.))
                            .bg(rgb(theme().success_bg))
                            .border_1()
                            .border_color(rgb(theme().success_border))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme().success))
                                    .child(tr("当前已是最新版本", "GitHalo is up to date")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(theme().muted))
                                    .child(if is_zh() {
                                        format!("当前使用的 GitHalo v{display_ver} 已是最新版本。")
                                    } else {
                                        format!(
                                            "GitHalo v{display_ver} is currently the newest version available."
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                text_button(
                                    "update-recheck",
                                    tr("重新检查", "Check Again"),
                                    false,
                                )
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.start_update_check(true, cx);
                                })),
                            )
                            .child(
                                text_button("update-close-latest", tr("完成", "Done"), true)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_overlay(window, cx);
                                    })),
                            ),
                    )
            }
            AppUpdateState::Available { release } => {
                let release_clone = release.clone();
                let skip_ver = release.version.clone();
                let release_url = release.html_url.clone();
                let size_hint = release.asset_size.map(format_bytes);
                let notes_text = if release.notes.is_empty() {
                    tr("此版本未附带详细说明。", "No release notes provided.").to_owned()
                } else {
                    release.notes.clone()
                };
                let has_asset = release.asset_url.is_some();

                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(8.))
                            .bg(rgb(theme().brand_bg))
                            .border_1()
                            .border_color(rgb(theme().brand_border))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(theme().brand_text))
                                            .child(if is_zh() {
                                                format!("发现新版本 v{}", release.version)
                                            } else {
                                                format!("GitHalo v{} is available", release.version)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(theme().muted))
                                            .child(match size_hint {
                                                Some(sz) if is_zh() => {
                                                    format!("安装包大小约 {sz}，下载后在后台校验")
                                                }
                                                Some(sz) => {
                                                    format!("Download size ~{sz}, verified in the background")
                                                }
                                                None => tr(
                                                    "在后台下载并校验更新包",
                                                    "Downloads and verifies the update in the background",
                                                )
                                                .to_owned(),
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("update-open-release-notes")
                                    .role(Role::Button)
                                    .tab_index(0)
                                    .px(px(7.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .text_size(px(11.))
                                    .text_color(rgb(theme().link))
                                    .hover(|s| s.bg(rgb(theme().hover)))
                                    .child(tr("发行说明 ↗", "Release Notes ↗"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.open_url(&release_url);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("update-release-notes")
                            .max_h(px(210.))
                            .overflow_y_scroll()
                            .px(px(12.))
                            .py(px(10.))
                            .rounded(px(7.))
                            .bg(rgb(theme().card))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(rgb(theme().text))
                            .child(notes_text),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                text_button(
                                    "update-skip-version",
                                    tr("跳过此版本", "Skip This Version"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.skip_update_version(skip_ver.clone(), window, cx);
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        text_button(
                                            "update-later",
                                            tr("稍后再说", "Later"),
                                            false,
                                        )
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.close_overlay(window, cx);
                                        })),
                                    )
                                    .when(has_asset, |row| {
                                        row.child(
                                            text_button(
                                                "update-start-download",
                                                tr("下载更新", "Download Update"),
                                                true,
                                            )
                                            .on_click(cx.listener(
                                                move |view, _, _, cx| {
                                                    view.start_update_download(
                                                        release_clone.clone(),
                                                        cx,
                                                    );
                                                },
                                            )),
                                        )
                                    }),
                            ),
                    )
            }
            AppUpdateState::Downloading {
                release,
                downloaded,
                total,
                percent,
                stage,
                ..
            } => {
                let pct = percent.unwrap_or(0);
                let stage_label = match stage {
                    DownloadStage::Downloading => {
                        let bytes_text = match total {
                            Some(t) => {
                                format!("{} / {}", format_bytes(*downloaded), format_bytes(*t))
                            }
                            None => format_bytes(*downloaded),
                        };
                        if is_zh() {
                            format!(
                                "正在下载 GitHalo v{}（{bytes_text} · {pct}%）",
                                release.version
                            )
                        } else {
                            format!(
                                "Downloading GitHalo v{} ({bytes_text} · {pct}%)",
                                release.version
                            )
                        }
                    }
                    DownloadStage::VerifyingChecksum => {
                        tr("正在校验安装包完整性…", "Verifying package integrity…").to_owned()
                    }
                    DownloadStage::ExtractingApp => {
                        tr("正在准备新版本应用…", "Preparing application bundle…").to_owned()
                    }
                    DownloadStage::VerifyingSignature => {
                        tr("正在校验安全签名…", "Verifying application signature…").to_owned()
                    }
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(14.))
                            .rounded(px(8.))
                            .bg(rgb(theme().card))
                            .border_1()
                            .border_color(rgb(theme().border))
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme().text))
                                    .child(stage_label),
                            )
                            .child(
                                div()
                                    .h(px(7.))
                                    .w_full()
                                    .rounded(px(999.))
                                    .bg(rgb(theme().border))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui::relative(pct as f32 / 100.0))
                                            .rounded(px(999.))
                                            .bg(rgb(theme().brand)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(theme().subtle))
                                    .child(tr(
                                        "可以关闭弹窗继续工作，右下角状态栏会持续显示下载进度与更新提示。",
                                        "You may close this dialog; progress stays visible in the bottom-right status bar.",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                text_button(
                                    "update-cancel-download",
                                    tr("取消下载", "Cancel"),
                                    false,
                                )
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.cancel_update_download(cx);
                                })),
                            )
                            .child(
                                text_button(
                                    "update-hide-downloading",
                                    tr("后台下载", "Continue in Background"),
                                    true,
                                )
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.close_overlay(window, cx);
                                })),
                            ),
                    )
            }
            AppUpdateState::ReadyToRestart { prepared } => {
                let in_place = prepared.can_in_place_restart();
                let ver = &prepared.release.version;
                let desc = if in_place {
                    if is_zh() {
                        format!(
                            "GitHalo v{ver} 已下载并通过完整性与安全签名校验。点击下方按钮将自动完成更新并重新启动。"
                        )
                    } else {
                        format!(
                            "GitHalo v{ver} is downloaded and verified. Click below to finish updating and relaunch."
                        )
                    }
                } else if is_zh() {
                    format!("GitHalo v{ver} 已下载并校验完成。点击下方按钮打开更新包。")
                } else {
                    format!("GitHalo v{ver} is downloaded and verified. Open the package below.")
                };
                let primary_label = if in_place {
                    tr("立即重启并更新", "Restart & Update Now")
                } else {
                    tr("打开更新包", "Open Update Package")
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(14.))
                            .rounded(px(8.))
                            .bg(rgb(theme().success_bg))
                            .border_1()
                            .border_color(rgb(theme().success_border))
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(theme().success))
                                    .child(if is_zh() {
                                        format!("新版本 v{ver} 已准备就绪")
                                    } else {
                                        format!("GitHalo v{ver} is ready to install")
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(17.))
                                    .text_color(rgb(theme().text))
                                    .child(desc),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                text_button("update-restart-later", tr("稍后", "Later"), false)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.close_overlay(window, cx);
                                    })),
                            )
                            .child(
                                text_button("update-install-now", primary_label, true).on_click(
                                    cx.listener(|view, _, window, cx| {
                                        view.request_restart_update(window, cx);
                                    }),
                                ),
                            ),
                    )
            }
            AppUpdateState::Error { message, release } => {
                let retry_release = release.clone();
                let open_url = release
                    .as_ref()
                    .map(|r| r.html_url.clone())
                    .unwrap_or_else(|| RELEASES_PAGE_URL.to_owned());
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        div()
                            .px(px(14.))
                            .py(px(12.))
                            .rounded(px(8.))
                            .bg(rgb(theme().danger_bg))
                            .border_1()
                            .border_color(rgb(theme().danger_border))
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(rgb(theme().error))
                            .child(message.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                text_button(
                                    "update-open-releases-fallback",
                                    tr("手动下载", "Download Manually"),
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |_, _, _, cx| {
                                        cx.open_url(&open_url);
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        text_button(
                                            "update-close-error",
                                            tr("关闭", "Close"),
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(|view, _, window, cx| {
                                                view.close_overlay(window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        text_button("update-retry", tr("重试", "Retry"), true)
                                            .on_click(cx.listener(move |view, _, _, cx| {
                                                if let Some(rel) = retry_release.clone() {
                                                    view.start_update_download(rel, cx);
                                                } else {
                                                    view.start_update_check(true, cx);
                                                }
                                            })),
                                    ),
                            ),
                    )
            }
        };

        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(header)
            .child(body)
    }

    /// 渲染主窗口右下角无打扰更新提示图标与进度徽章：
    /// 有新版本或就绪时仅显示下载托盘图标 + 提示小圆点，点击打开更新弹窗。
    pub(super) fn render_status_bar_update_pill(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let info = status_bar_pill_summary(&self.app_update)?;
        let t = theme();
        let (bg, border, fg, icon_color, dot_color, hover_bg, hover_border) = match info.tone {
            UpdateTone::Checking => (
                t.card, t.border, t.muted, t.muted, t.brand, t.hover, t.brand,
            ),
            UpdateTone::Available => (
                t.card,
                t.border,
                t.muted,
                t.muted,
                t.warning,
                t.hover,
                t.border_strong,
            ),
            UpdateTone::Downloading => (
                t.brand_bg,
                t.brand_border,
                t.brand_text,
                t.brand_text,
                t.brand,
                t.brand_bg,
                t.brand,
            ),
            UpdateTone::Ready => (
                t.success_bg,
                t.success_border,
                t.success,
                t.success,
                t.success,
                t.success_bg,
                t.success,
            ),
            UpdateTone::Error => (
                t.danger_bg,
                t.danger_border,
                t.error,
                t.error,
                t.error,
                t.danger_bg,
                t.error,
            ),
        };
        let tip = info.tooltip.clone();
        let h_pad = if info.label.is_some() { px(7.) } else { px(6.) };

        let icon_badge = div()
            .relative()
            .size(px(15.))
            .flex()
            .items_center()
            .justify_center()
            .child(icon_sized(Icon::DownloadTray, icon_color, 13.5))
            .when(info.show_dot, |badge| {
                badge.child(
                    div()
                        .absolute()
                        .top(px(-1.))
                        .right(px(-2.))
                        .size(px(6.5))
                        .rounded_full()
                        .bg(rgb(dot_color))
                        .border_1()
                        .border_color(rgb(bg)),
                )
            });

        Some(
            div()
                .id("status-bar-update-pill")
                .role(Role::Button)
                .tab_index(0)
                .aria_label(tip.clone())
                .cursor_pointer()
                .flex_shrink_0()
                .h(px(20.))
                .px(h_pad)
                .rounded(px(999.))
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(border))
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(fg))
                .hover(move |s| s.bg(rgb(hover_bg)).border_color(rgb(hover_border)))
                .tooltip(tooltip(tip))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|view, _, window, cx| {
                    view.open_update_dialog(window, cx);
                }))
                .child(icon_badge)
                .when_some(info.label, |pill_div, label| {
                    pill_div.child(div().whitespace_nowrap().child(label))
                })
                .when_some(info.progress, |pill_div, ratio| {
                    pill_div.child(
                        div()
                            .w(px(34.))
                            .h(px(4.))
                            .rounded(px(999.))
                            .bg(rgb(t.border_strong))
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(ratio.clamp(0.0, 1.0)))
                                    .rounded(px(999.))
                                    .bg(rgb(dot_color)),
                            ),
                    )
                })
                .into_any_element(),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UpdateTone {
    Checking,
    Available,
    Downloading,
    Ready,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
struct StatusBarUpdatePill {
    label: Option<String>,
    tooltip: String,
    tone: UpdateTone,
    show_dot: bool,
    progress: Option<f32>,
}

fn can_auto_check_in_state(state: &AppUpdateState) -> bool {
    matches!(
        state,
        AppUpdateState::Idle
            | AppUpdateState::UpToDate { .. }
            | AppUpdateState::Error { release: None, .. }
    )
}

fn download_stage_progress_ratio(stage: DownloadStage, percent: Option<u8>) -> f32 {
    match stage {
        DownloadStage::Downloading => (percent.unwrap_or(0) as f32 / 100.0).clamp(0.0, 1.0),
        DownloadStage::VerifyingChecksum => 0.94,
        DownloadStage::ExtractingApp => 0.97,
        DownloadStage::VerifyingSignature => 0.99,
    }
}

fn status_bar_pill_summary(state: &AppUpdateState) -> Option<StatusBarUpdatePill> {
    match state {
        AppUpdateState::Idle
        | AppUpdateState::UpToDate { .. }
        | AppUpdateState::Checking { manual: false }
        | AppUpdateState::Error { release: None, .. } => None,
        AppUpdateState::Checking { manual: true } => Some(StatusBarUpdatePill {
            label: Some(tr("检查更新…", "Checking…").to_owned()),
            tooltip: tr(
                "正在检查新版本，点击查看详情",
                "Checking for updates — click for details",
            )
            .to_owned(),
            tone: UpdateTone::Checking,
            show_dot: false,
            progress: None,
        }),
        AppUpdateState::Available { release } => Some(StatusBarUpdatePill {
            label: None,
            tooltip: if is_zh() {
                format!("发现新版本 v{} · 点击查看更新", release.version)
            } else {
                format!(
                    "GitHalo v{} is available — click to view update",
                    release.version
                )
            },
            tone: UpdateTone::Available,
            show_dot: true,
            progress: None,
        }),
        AppUpdateState::Downloading {
            release,
            percent,
            stage,
            ..
        } => {
            let ratio = download_stage_progress_ratio(*stage, *percent);
            let label = match stage {
                DownloadStage::Downloading => {
                    percent.map_or_else(|| tr("下载中", "Updating").to_owned(), |p| format!("{p}%"))
                }
                DownloadStage::VerifyingChecksum => tr("校验中", "Verifying").to_owned(),
                DownloadStage::ExtractingApp => tr("解压中", "Extracting").to_owned(),
                DownloadStage::VerifyingSignature => tr("验签中", "Signing").to_owned(),
            };
            let tooltip_text = if is_zh() {
                format!("正在更新至 v{}（{label}）· 点击查看详情", release.version)
            } else {
                format!(
                    "Updating to v{} ({label}) — click for details",
                    release.version
                )
            };
            Some(StatusBarUpdatePill {
                label: Some(label),
                tooltip: tooltip_text,
                tone: UpdateTone::Downloading,
                show_dot: false,
                progress: Some(ratio),
            })
        }
        AppUpdateState::ReadyToRestart { prepared } => {
            let ver = &prepared.release.version;
            let tooltip_text = if prepared.can_in_place_restart() {
                if is_zh() {
                    format!("新版本 v{ver} 已就绪 · 点击重启并更新")
                } else {
                    format!("GitHalo v{ver} ready — click to restart and update")
                }
            } else if is_zh() {
                format!("新版本 v{ver} 已就绪 · 点击打开更新包")
            } else {
                format!("GitHalo v{ver} ready — click to open package")
            };
            Some(StatusBarUpdatePill {
                label: None,
                tooltip: tooltip_text,
                tone: UpdateTone::Ready,
                show_dot: true,
                progress: None,
            })
        }
        AppUpdateState::Error {
            release: Some(release),
            ..
        } => {
            let ver = &release.version;
            Some(StatusBarUpdatePill {
                label: None,
                tooltip: if is_zh() {
                    format!("v{ver} 更新下载失败 · 点击重试")
                } else {
                    format!("Failed to download v{ver} — click to retry")
                },
                tone: UpdateTone::Error,
                show_dot: true,
                progress: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release(version: &str) -> ReleaseInfo {
        ReleaseInfo {
            version: version.to_owned(),
            tag_name: format!("v{version}"),
            name: format!("v{version}"),
            notes: "### Highlights\n- Faster Diff rendering\n- Code font settings\n".to_owned(),
            html_url: "https://github.com/chobitsX/githalo/releases".to_owned(),
            published_at: None,
            asset_name: Some("GitHalo.dmg".to_owned()),
            asset_url: Some("https://example.com/GitHalo.dmg".to_owned()),
            asset_size: Some(12 * 1024 * 1024),
            sha256_url: None,
        }
    }

    #[test]
    fn can_auto_check_in_state_allows_idle_uptodate_and_check_error_only() {
        let rel = sample_release("1.0.0");
        assert!(can_auto_check_in_state(&AppUpdateState::Idle));
        assert!(can_auto_check_in_state(&AppUpdateState::UpToDate {
            version: "1.0.0".to_owned(),
        }));
        assert!(can_auto_check_in_state(&AppUpdateState::Error {
            message: "offline".to_owned(),
            release: None,
        }));

        assert!(!can_auto_check_in_state(&AppUpdateState::Checking {
            manual: false,
        }));
        assert!(!can_auto_check_in_state(&AppUpdateState::Checking {
            manual: true,
        }));
        assert!(!can_auto_check_in_state(&AppUpdateState::Available {
            release: rel.clone(),
        }));
        assert!(!can_auto_check_in_state(&AppUpdateState::Downloading {
            release: rel.clone(),
            downloaded: 10,
            total: Some(100),
            percent: Some(10),
            stage: DownloadStage::Downloading,
            cancel: Arc::new(AtomicBool::new(false)),
        }));
        assert!(!can_auto_check_in_state(&AppUpdateState::ReadyToRestart {
            prepared: PreparedUpdate {
                release: rel.clone(),
                package_path: std::path::PathBuf::from("/tmp/GitHalo.dmg"),
                staged_app_path: None,
                install_target: None,
            },
        }));
        assert!(!can_auto_check_in_state(&AppUpdateState::Error {
            message: "checksum mismatch".to_owned(),
            release: Some(rel),
        }));
    }

    #[test]
    fn status_bar_pill_summary_tracks_each_update_stage() {
        let rel = sample_release("1.2.0");
        assert!(status_bar_pill_summary(&AppUpdateState::Idle).is_none());
        assert!(
            status_bar_pill_summary(&AppUpdateState::UpToDate {
                version: "1.2.0".to_owned()
            })
            .is_none()
        );
        assert!(status_bar_pill_summary(&AppUpdateState::Checking { manual: false }).is_none());
        assert!(
            status_bar_pill_summary(&AppUpdateState::Error {
                message: "offline".to_owned(),
                release: None,
            })
            .is_none()
        );

        let checking = status_bar_pill_summary(&AppUpdateState::Checking { manual: true }).unwrap();
        assert_eq!(checking.tone, UpdateTone::Checking);
        assert!(checking.label.is_some());
        assert!(!checking.show_dot);
        assert!(checking.progress.is_none());

        let available = status_bar_pill_summary(&AppUpdateState::Available {
            release: rel.clone(),
        })
        .unwrap();
        assert_eq!(available.tone, UpdateTone::Available);
        assert!(available.label.is_none());
        assert!(available.show_dot);
        assert!(available.tooltip.contains("1.2.0"));

        let downloading = status_bar_pill_summary(&AppUpdateState::Downloading {
            release: rel.clone(),
            downloaded: 42,
            total: Some(100),
            percent: Some(42),
            stage: DownloadStage::Downloading,
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
        assert_eq!(downloading.tone, UpdateTone::Downloading);
        assert_eq!(downloading.label.as_deref(), Some("42%"));
        assert!(!downloading.show_dot);
        assert!((downloading.progress.unwrap() - 0.42).abs() < 0.001);

        let verifying = status_bar_pill_summary(&AppUpdateState::Downloading {
            release: rel.clone(),
            downloaded: 100,
            total: Some(100),
            percent: Some(100),
            stage: DownloadStage::VerifyingSignature,
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
        assert_eq!(verifying.tone, UpdateTone::Downloading);
        assert!(verifying.progress.unwrap() > 0.95);

        let ready = status_bar_pill_summary(&AppUpdateState::ReadyToRestart {
            prepared: PreparedUpdate {
                release: rel.clone(),
                package_path: std::path::PathBuf::from("/tmp/GitHalo.dmg"),
                staged_app_path: Some(std::path::PathBuf::from("/tmp/GitHalo.app")),
                install_target: Some(std::path::PathBuf::from("/Applications/GitHalo.app")),
            },
        })
        .unwrap();
        assert_eq!(ready.tone, UpdateTone::Ready);
        assert!(ready.label.is_none());
        assert!(ready.show_dot);
        assert!(ready.tooltip.contains("1.2.0"));

        let err_dl = status_bar_pill_summary(&AppUpdateState::Error {
            message: "checksum mismatch".to_owned(),
            release: Some(rel),
        })
        .unwrap();
        assert_eq!(err_dl.tone, UpdateTone::Error);
        assert!(err_dl.label.is_none());
        assert!(err_dl.show_dot);
        assert!(err_dl.tooltip.contains("1.2.0"));
    }
}
