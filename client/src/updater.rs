//! 应用内自动更新引擎：基于 GitHub Releases API 检测新版本、流式下载、
//! SHA-256 与 Apple 代码签名校验，以及 macOS `.app` 原子替换重启。
//!
//! 零新增 Cargo 依赖：全部网络请求与打包校验均通过系统原生工具（`curl` /
//! `shasum` / `hdiutil` / `ditto` / `codesign`）在后台线程异步执行，天然复用系统代理与 TLS 证书链。

use std::cmp::Ordering;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::i18n::{is_zh, tr};

/// Cancellation message; producers and `is_download_cancelled` must stay in sync across locales.
fn download_cancelled() -> &'static str {
    tr("已取消下载", "Download cancelled")
}

/// Accepts the message of either locale, since the UI language can change while a download runs.
fn is_download_cancelled(err: &str) -> bool {
    err == "已取消下载" || err == "Download cancelled"
}

/// GitHub 仓库最新发布接口。
pub const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/chobitsX/githalo/releases/latest";
/// GitHub Releases 页面（用于兜底或查看详情）。
pub const RELEASES_PAGE_URL: &str = "https://github.com/chobitsX/githalo/releases";
/// 自动检查更新的默认冷却间隔（1 小时）。
pub const AUTO_CHECK_INTERVAL_SECS: u64 = 60 * 60;
/// 本项目 Apple Developer ID 团队标识，用于核验已签名更新包的来源一致性。
#[cfg(target_os = "macos")]
const EXPECTED_TEAM_ID: &str = "6L8C6235P9";

/// 语义化版本号（支持 `v0.8.0` 与预发布后缀）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        // 仅允许剥离至多一个前导 `v` / `V`，拒绝 `vv1.0.0` 等畸形标签。
        let trimmed = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        if trimmed.is_empty() {
            return None;
        }
        // 剥离构建元数据 `+...`
        let without_build = trimmed.split('+').next().unwrap_or(trimmed);
        let (core, pre) = match without_build.split_once('-') {
            Some((_, "")) => return None,
            Some((c, p)) => {
                // 预发布标识符不得含空段（如 `1.0.0-beta..1`）或非法路径字符。
                if p.split('.').any(|seg| {
                    seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }) {
                    return None;
                }
                (c, Some(p.to_owned()))
            }
            None => (without_build, None),
        };
        let mut nums = core.split('.');
        let major = nums.next()?.parse::<u64>().ok()?;
        let minor = nums.next().unwrap_or("0").parse::<u64>().ok()?;
        let patch = nums.next().unwrap_or("0").parse::<u64>().ok()?;
        if nums.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            prerelease: pre,
        })
    }

    pub fn display_clean(&self) -> String {
        match &self.prerelease {
            Some(pre) => format!("{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => format!("{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

/// 按 SemVer 2.0.0 规范逐段比较预发布标识：纯数字段按数值比较（如 `beta.10 > beta.2`），
/// 数字段优先级低于非数字段，前缀相同时段数更多者更高。
fn cmp_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let ord = match (sa.parse::<u64>(), sb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                // 正式版高于同主次补丁号的预发布版
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => cmp_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 从 GitHub Release 解析出的新版本元信息与下载地址。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseInfo {
    /// 规范化版本号（不带 `v` 前缀，例如 `0.8.1`）。
    pub version: String,
    /// 原始 GitHub Tag（例如 `v0.8.1`）。
    pub tag_name: String,
    /// 发布标题。
    pub name: String,
    /// Release Notes 正文。
    pub notes: String,
    /// Release 页面链接。
    pub html_url: String,
    /// 发布时间（ISO 8601 字符串，可选）。
    pub published_at: Option<String>,
    /// 当前平台对应的安装包直链（macOS 磁盘映像或 Windows 便携压缩包）。
    pub asset_url: Option<String>,
    /// 安装包文件名。
    pub asset_name: Option<String>,
    /// 安装包总字节数（用于精准进度条）。
    pub asset_size: Option<u64>,
    /// 对应的 `.sha256` 校验文件直链。
    pub sha256_url: Option<String>,
}

/// 检测更新的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CheckUpdateOutcome {
    UpToDate { current: String, latest: String },
    Available(ReleaseInfo),
}

/// 下载与校验阶段的实时进度回报。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DownloadProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub percent: Option<u8>,
    pub stage: DownloadStage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DownloadStage {
    Downloading,
    VerifyingChecksum,
    ExtractingApp,
    VerifyingSignature,
}

/// 下载并校验完成的就绪更新包。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedUpdate {
    pub release: ReleaseInfo,
    pub package_path: PathBuf,
    /// macOS 下从 `.dmg` 提取并完成签名校验的 `GitHalo.app` 临时路径。
    pub staged_app_path: Option<PathBuf>,
    /// 若当前正从可写的 `.app` 包运行，记录其目标替换路径（如 `/Applications/GitHalo.app`）。
    pub install_target: Option<PathBuf>,
}

impl PreparedUpdate {
    pub fn can_in_place_restart(&self) -> bool {
        self.staged_app_path.is_some() && self.install_target.is_some()
    }
}

/// 执行更新安装后需要主进程配合的动作。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallAction {
    /// 更新守护脚本已启动，主进程应立即退出以完成原子替换并自动重启。
    RestartNow,
    /// 无法原地替换（如开发运行或目录只读），已改为打开下载好的 `.dmg` 安装包。
    OpenedInstaller,
}

/// 当前 Unix 秒时间戳。
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 判断是否已超过自动检测冷却间隔（从未检查过时始终返回 `true`）。
pub fn should_auto_check(last_check_epoch: u64, now_epoch: u64) -> bool {
    last_check_epoch == 0 || now_epoch.saturating_sub(last_check_epoch) >= AUTO_CHECK_INTERVAL_SECS
}

/// 请求 GitHub Releases API 检测是否有更新版本（内置瞬态故障重试与 macOS 系统代理探测）。
pub fn check_latest_release(current_version: &str) -> Result<CheckUpdateOutcome, String> {
    let user_agent = format!("GitHalo/{current_version}");
    let header_ua = format!("User-Agent: {user_agent}");
    let args = [
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--connect-timeout",
        "10",
        "--max-time",
        "20",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "X-GitHub-Api-Version: 2022-11-28",
        "-H",
    ];
    let extra = [header_ua, LATEST_RELEASE_API.to_owned()];
    let attempts = build_proxy_attempts(detect_system_proxy_for_url(LATEST_RELEASE_API), 3);
    let backoff = [Duration::from_millis(600), Duration::from_millis(1500)];

    for (idx, proxy) in attempts.iter().enumerate() {
        let output = run_curl_capture(&args, &extra, proxy.as_deref(), None, 2 * 1024 * 1024)
            .map_err(|e| {
                if is_zh() {
                    format!("无法调用系统 curl 检查更新（{e}）")
                } else {
                    format!("Could not run the system curl to check for updates ({e})")
                }
            })?;

        if output.exit_code == Some(0) {
            let body = String::from_utf8(output.stdout).map_err(|_| {
                tr(
                    "更新服务返回了无效的响应数据",
                    "The update service returned invalid response data",
                )
                .to_owned()
            })?;
            return evaluate_release_json(&body, current_version);
        }

        let lower = output.stderr.to_ascii_lowercase();
        if has_http_status_code(&lower, "403") || has_http_status_code(&lower, "429") {
            return Err(tr(
                "检查更新请求过于频繁，请稍后再试或选择手动下载",
                "Too many update checks. Try again later or download manually",
            )
            .into());
        }

        let has_next = idx + 1 < attempts.len();
        if has_next && is_retryable_curl_failure(output.exit_code, &output.stderr) {
            let _ = sleep_with_cancel(backoff[idx], None);
            continue;
        }

        return Err(if is_zh() {
            format!(
                "检查更新失败（{}）",
                summarize_curl_error(output.exit_code, &output.stderr)
            )
        } else {
            format!(
                "Update check failed ({})",
                summarize_curl_error(output.exit_code, &output.stderr)
            )
        });
    }

    Err(tr("检查更新失败", "Update check failed").into())
}

/// 解析 GitHub Release JSON 并与当前版本比对。
pub fn evaluate_release_json(
    json: &str,
    current_version: &str,
) -> Result<CheckUpdateOutcome, String> {
    let release = parse_github_release_json(json)?;
    let current = SemVer::parse(current_version).ok_or_else(|| {
        if is_zh() {
            format!("无效的当前版本号：{current_version}")
        } else {
            format!("Invalid current version: {current_version}")
        }
    })?;
    let latest = SemVer::parse(&release.version).ok_or_else(|| {
        if is_zh() {
            format!("更新服务返回了无效版本号：{}", release.tag_name)
        } else {
            format!(
                "The update service returned an invalid version: {}",
                release.tag_name
            )
        }
    })?;

    if latest > current {
        Ok(CheckUpdateOutcome::Available(release))
    } else {
        Ok(CheckUpdateOutcome::UpToDate {
            current: current.display_clean(),
            latest: latest.display_clean(),
        })
    }
}

/// 校验远程返回的目录名/文件名仅为安全单级名称，杜绝路径穿越写入缓存外目录。
fn validate_single_path_segment(name: &str, label: &str) -> Result<(), String> {
    if name.is_empty()
        || name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\0')
    {
        return Err(if is_zh() {
            format!("更新元信息包含非法的{label}：{name}")
        } else {
            format!("The update metadata contains an invalid {label}: {name}")
        });
    }
    Ok(())
}

/// 后台下载新版本安装包并完成校验与准备。
pub fn download_and_prepare_update(
    release: &ReleaseInfo,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<PreparedUpdate, String> {
    let Some(asset_url) = release.asset_url.as_deref() else {
        return Err(tr(
            "该版本暂未提供当前平台的安装包，请选择手动下载",
            "This release has no installer for the current platform. Download it manually",
        )
        .into());
    };
    let asset_name = release.asset_name.clone().ok_or(tr(
        "缺少当前平台的更新包文件名",
        "The update package file name for the current platform is missing",
    ))?;
    validate_single_path_segment(&release.version, tr("版本号", "version"))?;
    validate_single_path_segment(&asset_name, tr("安装包文件名", "installer file name"))?;

    let updates_root = updates_cache_root()?;
    fs::create_dir_all(&updates_root).map_err(|e| {
        if is_zh() {
            format!("无法创建更新缓存目录（{e}）")
        } else {
            format!("Could not create the update cache directory ({e})")
        }
    })?;
    cleanup_old_update_dirs(&updates_root, &release.version);

    let version_dir = updates_root.join(&release.version);
    fs::create_dir_all(&version_dir).map_err(|e| {
        if is_zh() {
            format!("无法创建版本缓存目录（{e}）")
        } else {
            format!("Could not create the version cache directory ({e})")
        }
    })?;
    let package_path = version_dir.join(&asset_name);
    let partial_path = version_dir.join(format!("{asset_name}.part"));
    let _ = fs::remove_file(&partial_path);

    // 若 Release 发布了 `.sha256` 校验文件，下载失败必须直接报错，绝不静默跳过完整性校验。
    let expected_sha256 = if let Some(sha_url) = release.sha256_url.as_deref() {
        Some(fetch_expected_sha256(sha_url, cancel)?)
    } else {
        #[cfg(windows)]
        return Err(tr(
            "Windows 更新包缺少配套 SHA-256 校验文件",
            "The Windows update package has no matching SHA-256 checksum file",
        )
        .into());
        #[cfg(not(windows))]
        None
    };

    // 若缓存中已存在完整且通过 SHA-256 校验的安装包，直接复用跳过重复下载。
    let already_cached = package_path.is_file()
        && match expected_sha256.as_deref() {
            Some(expected) => compute_file_sha256(&package_path)
                .ok()
                .is_some_and(|actual| actual.eq_ignore_ascii_case(expected)),
            None => release
                .asset_size
                .is_some_and(|size| fs::metadata(&package_path).is_ok_and(|m| m.len() == size)),
        };

    if !already_cached {
        on_progress(DownloadProgress {
            downloaded: 0,
            total: release.asset_size,
            percent: Some(0),
            stage: DownloadStage::Downloading,
        });
        download_file_with_progress(
            asset_url,
            &partial_path,
            release.asset_size,
            cancel,
            &mut on_progress,
        )?;
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = fs::remove_file(&partial_path);
            return Err(download_cancelled().into());
        }
        fs::rename(&partial_path, &package_path).map_err(|e| {
            if is_zh() {
                format!("无法保存下载的安装包（{e}）")
            } else {
                format!("Could not save the downloaded installer ({e})")
            }
        })?;
    }

    if let Some(expected) = expected_sha256.as_deref() {
        on_progress(DownloadProgress {
            downloaded: release.asset_size.unwrap_or(0),
            total: release.asset_size,
            percent: Some(100),
            stage: DownloadStage::VerifyingChecksum,
        });
        let actual = compute_file_sha256(&package_path)?;
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(&package_path);
            return Err(tr(
                "安装包 SHA-256 校验未通过，文件可能已损坏，请重试下载",
                "The installer failed the SHA-256 check and may be corrupted. Download it again",
            )
            .into());
        }
    }

    #[cfg(target_os = "macos")]
    let (staged_app_path, install_target) = {
        on_progress(DownloadProgress {
            downloaded: release.asset_size.unwrap_or(0),
            total: release.asset_size,
            percent: Some(100),
            stage: DownloadStage::ExtractingApp,
        });
        let staged = extract_app_from_dmg(&package_path, &version_dir, cancel)?;
        on_progress(DownloadProgress {
            downloaded: release.asset_size.unwrap_or(0),
            total: release.asset_size,
            percent: Some(100),
            stage: DownloadStage::VerifyingSignature,
        });
        verify_macos_app_signature(&staged)?;
        let target = detect_writable_running_app_bundle();
        (Some(staged), target)
    };

    #[cfg(not(target_os = "macos"))]
    let (staged_app_path, install_target) = (None, None);

    Ok(PreparedUpdate {
        release: release.clone(),
        package_path,
        staged_app_path,
        install_target,
    })
}

/// 应用已校验就绪的更新包：支持原地原子替换 `.app` 并重启，或平滑降级打开 `.dmg`。
pub fn apply_prepared_update_and_relaunch(
    prepared: &PreparedUpdate,
) -> Result<InstallAction, String> {
    #[cfg(target_os = "macos")]
    if let (Some(staged_app), Some(target_app)) =
        (&prepared.staged_app_path, &prepared.install_target)
    {
        if !staged_app.is_dir() {
            return Err(tr(
                "已下载的更新包不存在，请重新下载",
                "The downloaded update package does not exist. Download it again",
            )
            .into());
        }
        // 安装替换前复验代码签名，防止下载完成与用户点击重启之间缓存目录被篡改（TOCTOU）。
        verify_macos_app_signature(staged_app)?;
        spawn_macos_replace_and_relaunch(staged_app, target_app, &prepared.package_path)?;
        return Ok(InstallAction::RestartNow);
    }

    open_installer_file(&prepared.package_path)?;
    Ok(InstallAction::OpenedInstaller)
}

fn open_installer_file(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let status = Command::new("open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| {
            if is_zh() {
                format!("无法打开安装包（{e}）")
            } else {
                format!("Could not open the installer ({e})")
            }
        })?;

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    let status = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| {
            if is_zh() {
                format!("无法打开安装包（{e}）")
            } else {
                format!("Could not open the installer ({e})")
            }
        })?;

    #[cfg(windows)]
    return crate::platform::open_file(path);
    #[cfg(not(windows))]
    if status.success() {
        Ok(())
    } else {
        Err(if is_zh() {
            format!("无法打开安装包（{status}）")
        } else {
            format!("Could not open the installer ({status})")
        })
    }
}

fn updates_cache_root() -> Result<PathBuf, String> {
    dirs::cache_dir()
        .or_else(dirs::data_local_dir)
        .map(|base| base.join("githalo").join("updates"))
        .ok_or_else(|| {
            tr(
                "无法定位系统缓存目录",
                "Could not locate the system cache directory",
            )
            .to_owned()
        })
}

fn cleanup_old_update_dirs(root: &Path, keep_version: &str) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy() != keep_version {
            let path = entry.path();
            if path.is_dir() {
                let _ = fs::remove_dir_all(&path);
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

fn has_explicit_env_proxy() -> bool {
    ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|val| !val.is_empty()))
}

#[cfg(any(target_os = "macos", test))]
fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

#[cfg(any(target_os = "macos", test))]
fn extract_url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, after)| after);
    let authority = rest.split(['/', '?', '#']).next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, right)| right);
    if let Some(after_bracket) = host_port.strip_prefix('[') {
        let end = after_bracket.find(']')?;
        let inner = after_bracket[..end].trim();
        return (!inner.is_empty()).then_some(inner);
    }
    let host = host_port
        .split_once(':')
        .map_or(host_port, |(h, _)| h)
        .trim();
    (!host.is_empty()).then_some(host)
}

#[cfg(any(target_os = "macos", test))]
fn is_valid_proxy_host(host: &str) -> bool {
    let bare = strip_ipv6_brackets(host.trim());
    !bare.is_empty()
        && bare.bytes().all(|b| {
            !b.is_ascii_control()
                && !b.is_ascii_whitespace()
                && !matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#')
        })
}

#[cfg(any(target_os = "macos", test))]
fn host_matches_exception(host: &str, pattern: &str) -> bool {
    let host = strip_ipv6_brackets(host.trim()).to_ascii_lowercase();
    let pat = strip_ipv6_brackets(pattern.trim()).to_ascii_lowercase();
    if host.is_empty() || pat.is_empty() {
        return false;
    }
    if host == pat {
        return true;
    }
    if let Some(suffix) = pat.strip_prefix('*') {
        if suffix.is_empty() {
            return true;
        }
        if let Some(bare_domain) = suffix.strip_prefix('.') {
            return host.ends_with(suffix) || host == bare_domain;
        }
        return host.ends_with(suffix);
    }
    if let Some(prefix) = pat.strip_suffix('*') {
        return host.starts_with(prefix);
    }
    if let Some(bare_domain) = pat.strip_prefix('.') {
        return host.ends_with(&pat) || host == bare_domain;
    }
    false
}

#[cfg(any(target_os = "macos", test))]
fn format_proxy_url(scheme: &str, host: &str, port: u16) -> Option<String> {
    let trimmed = host.trim();
    if !is_valid_proxy_host(trimmed) || port == 0 {
        return None;
    }
    let bare = strip_ipv6_brackets(trimmed);
    if bare.contains(':') {
        Some(format!("{scheme}://[{bare}]:{port}"))
    } else {
        Some(format!("{scheme}://{bare}:{port}"))
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_scutil_proxy(output: &str, target_host: &str) -> Option<String> {
    let mut in_exceptions = false;
    let mut exceptions: Vec<&str> = Vec::new();
    let mut https_enable = false;
    let mut https_host: Option<&str> = None;
    let mut https_port: Option<u16> = None;
    let mut socks_enable = false;
    let mut socks_host: Option<&str> = None;
    let mut socks_port: Option<u16> = None;
    let mut http_enable = false;
    let mut http_host: Option<&str> = None;
    let mut http_port: Option<u16> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
                continue;
            }
            if let Some((_, pat)) = line.split_once(':') {
                let pat = pat.trim();
                if !pat.is_empty() {
                    exceptions.push(pat);
                }
            }
            continue;
        }
        if line.starts_with("ExceptionsList") && line.contains('{') {
            in_exceptions = true;
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if val.starts_with('<') {
            continue;
        }
        let is_enabled = val == "1" || val.eq_ignore_ascii_case("true");
        let parsed_port = val.parse::<u16>().ok().filter(|&p| p > 0);
        match key {
            "HTTPSEnable" => https_enable = is_enabled,
            "HTTPSProxy" => https_host = Some(val),
            "HTTPSPort" => https_port = parsed_port,
            "SOCKSEnable" => socks_enable = is_enabled,
            "SOCKSProxy" => socks_host = Some(val),
            "SOCKSPort" => socks_port = parsed_port,
            "HTTPEnable" => http_enable = is_enabled,
            "HTTPProxy" => http_host = Some(val),
            "HTTPPort" => http_port = parsed_port,
            _ => {}
        }
    }

    if !target_host.is_empty()
        && exceptions
            .iter()
            .any(|pat| host_matches_exception(target_host, pat))
    {
        return None;
    }

    for (scheme, enabled, host, port) in [
        ("http", https_enable, https_host, https_port),
        ("socks5h", socks_enable, socks_host, socks_port),
        ("http", http_enable, http_host, http_port),
    ] {
        if enabled
            && let (Some(h), Some(p)) = (host, port)
            && let Some(url) = format_proxy_url(scheme, h, p)
        {
            return Some(url);
        }
    }
    None
}

fn detect_system_proxy_for_url(url: &str) -> Option<String> {
    if has_explicit_env_proxy() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let host = extract_url_host(url)?;
        let output = Command::new("scutil")
            .arg("--proxy")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        parse_macos_scutil_proxy(&text, host)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        None
    }
}

fn build_proxy_attempts(
    detected_proxy: Option<String>,
    max_attempts: usize,
) -> Vec<Option<String>> {
    if max_attempts == 0 {
        return Vec::new();
    }
    let Some(proxy) = detected_proxy else {
        return vec![None; max_attempts];
    };
    if max_attempts == 1 {
        return vec![Some(proxy)];
    }
    let mut attempts = vec![Some(proxy); max_attempts - 1];
    // 末次尝试自动回退直连，避免系统代理临时不可用导致彻底无法更新。
    attempts.push(None);
    attempts
}

fn has_http_status_code(lower_text: &str, code: &str) -> bool {
    let bytes = lower_text.as_bytes();
    for (start, _) in lower_text.match_indices(code) {
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_digit();
        let end = start + code.len();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn is_retryable_curl_failure(exit_code: Option<i32>, stderr: &str) -> bool {
    if matches!(exit_code, Some(2..=4)) {
        return false;
    }
    let lower = stderr.to_ascii_lowercase();
    for non_retry_code in ["400", "401", "403", "404", "410", "429"] {
        if has_http_status_code(&lower, non_retry_code) {
            return false;
        }
    }
    if matches!(
        exit_code,
        Some(5..=7 | 18 | 22 | 28 | 35 | 52 | 55 | 56 | 92)
    ) {
        return true;
    }
    [
        "ssl_error_syscall",
        "ssl connect",
        "connection reset",
        "broken pipe",
        "timed out",
        "timeout",
        "could not resolve",
        "connection refused",
        "network is unreachable",
        "empty reply",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || ["502", "503", "504"]
            .iter()
            .any(|code| has_http_status_code(&lower, code))
}

fn summarize_curl_error(exit_code: Option<i32>, stderr: &str) -> String {
    let compact = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = compact.to_ascii_lowercase();

    let hint = if lower.contains("ssl_error_syscall") || exit_code == Some(35) {
        Some(tr("TLS 连接被重置", "TLS connection was reset"))
    } else if lower.contains("timed out") || exit_code == Some(28) {
        Some(tr("网络请求超时", "Network request timed out"))
    } else if lower.contains("could not resolve") || exit_code == Some(6) {
        Some(tr("无法解析域名", "Could not resolve the host name"))
    } else if exit_code == Some(7) {
        Some(tr("无法连接服务器", "Could not connect to the server"))
    } else if has_http_status_code(&lower, "404") {
        Some(tr(
            "远端文件不存在（404）",
            "The remote file does not exist (404)",
        ))
    } else if has_http_status_code(&lower, "403") {
        Some(tr(
            "请求被拒绝或触发限流（403）",
            "Request denied or rate limited (403)",
        ))
    } else if ["502", "503", "504"]
        .iter()
        .any(|c| has_http_status_code(&lower, c))
    {
        Some(tr(
            "远端服务暂时不可用",
            "The remote service is temporarily unavailable",
        ))
    } else if lower.contains("proxy") || exit_code == Some(5) {
        Some(tr("代理连接失败", "Proxy connection failed"))
    } else {
        None
    };

    let truncated = if compact.chars().count() > 180 {
        let mut s: String = compact.chars().take(180).collect();
        s.push('…');
        s
    } else {
        compact
    };

    match (hint, truncated.is_empty()) {
        (Some(h), false) => {
            if is_zh() {
                format!("{h}：{truncated}")
            } else {
                format!("{h}: {truncated}")
            }
        }
        (Some(h), true) => h.to_owned(),
        (None, false) => truncated,
        (None, true) => match exit_code {
            Some(code) => {
                if is_zh() {
                    format!("退出码 {code}")
                } else {
                    format!("Exit code {code}")
                }
            }
            None => tr("请求被信号中断", "Request interrupted by a signal").to_owned(),
        },
    }
}

fn sleep_with_cancel(delay: Duration, cancel: Option<&Arc<AtomicBool>>) -> bool {
    let Some(flag) = cancel else {
        std::thread::sleep(delay);
        return true;
    };
    let slice = Duration::from_millis(50);
    let mut remaining = delay;
    while !remaining.is_zero() {
        if flag.load(AtomicOrdering::Relaxed) {
            return false;
        }
        let step = remaining.min(slice);
        std::thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    !flag.load(AtomicOrdering::Relaxed)
}

fn apply_proxy_env(cmd: &mut Command, proxy: Option<&str>) {
    if let Some(proxy_url) = proxy {
        cmd.env("HTTPS_PROXY", proxy_url)
            .env("https_proxy", proxy_url);
    }
}

struct CurlOutput {
    exit_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

fn run_curl_capture(
    args: &[&str],
    extra_args: &[String],
    proxy: Option<&str>,
    cancel: Option<&Arc<AtomicBool>>,
    max_stdout_bytes: usize,
) -> Result<CurlOutput, String> {
    if cancel.is_some_and(|flag| flag.load(AtomicOrdering::Relaxed)) {
        return Err(download_cancelled().into());
    }
    let mut cmd = crate::platform::background_command("curl");
    cmd.args(args)
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_proxy_env(&mut cmd, proxy);

    let mut child = cmd.spawn().map_err(|e| format!("{e}"))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout_pipe {
            let _ = out.take(max_stdout_bytes as u64).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(err) = stderr_pipe {
            let _ = err.take(64 * 1024).read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let status = if let Some(flag) = cancel {
        loop {
            if flag.load(AtomicOrdering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(download_cancelled().into());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(if is_zh() {
                        format!("等待网络请求失败（{e}）")
                    } else {
                        format!("Waiting for the network request failed ({e})")
                    });
                }
            }
        }
    } else {
        match child.wait() {
            Ok(status) => status,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(if is_zh() {
                    format!("等待网络请求失败（{e}）")
                } else {
                    format!("Waiting for the network request failed ({e})")
                });
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(CurlOutput {
        exit_code: status.code(),
        stdout,
        stderr,
    })
}

fn fetch_expected_sha256(url: &str, cancel: &Arc<AtomicBool>) -> Result<String, String> {
    let args = [
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--connect-timeout",
        "12",
        "--max-time",
        "25",
    ];
    let extra = [url.to_owned()];
    let attempts = build_proxy_attempts(detect_system_proxy_for_url(url), 3);
    let backoff = [Duration::from_millis(800), Duration::from_millis(1600)];

    for (idx, proxy) in attempts.iter().enumerate() {
        let output =
            match run_curl_capture(&args, &extra, proxy.as_deref(), Some(cancel), 64 * 1024) {
                Ok(out) => out,
                Err(err) if is_download_cancelled(&err) => return Err(err),
                Err(err) => {
                    return Err(if is_zh() {
                        format!("无法下载校验文件（{err}）")
                    } else {
                        format!("Could not download the checksum file ({err})")
                    });
                }
            };

        if output.exit_code == Some(0) {
            let text = String::from_utf8_lossy(&output.stdout);
            let token = text
                .split_whitespace()
                .next()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| {
                    tr("校验文件格式无效", "The checksum file format is invalid").to_owned()
                })?;
            return Ok(token.to_ascii_lowercase());
        }

        let has_next = idx + 1 < attempts.len();
        if has_next && is_retryable_curl_failure(output.exit_code, &output.stderr) {
            if !sleep_with_cancel(backoff[idx], Some(cancel)) {
                return Err(download_cancelled().into());
            }
            continue;
        }

        return Err(if is_zh() {
            format!(
                "无法下载 SHA-256 校验文件（{}）",
                summarize_curl_error(output.exit_code, &output.stderr)
            )
        } else {
            format!(
                "Could not download the SHA-256 checksum file ({})",
                summarize_curl_error(output.exit_code, &output.stderr)
            )
        });
    }

    Err(tr(
        "无法下载 SHA-256 校验文件",
        "Could not download the SHA-256 checksum file",
    )
    .into())
}

fn compute_file_sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path).map_err(|e| {
        if is_zh() {
            format!("无法读取更新包（{e}）")
        } else {
            format!("Could not read the update package ({e})")
        }
    })?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).map_err(|e| {
        if is_zh() {
            format!("无法计算 SHA-256（{e}）")
        } else {
            format!("Could not compute SHA-256 ({e})")
        }
    })?;
    Ok(format!("{:x}", digest.finalize()))
}

enum DownloadAttemptError {
    Cancelled,
    Startup(String),
    Failed {
        exit_code: Option<i32>,
        stderr: String,
    },
}

fn download_file_once(
    url: &str,
    dest: &Path,
    expected_total: Option<u64>,
    proxy: Option<&str>,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<(), DownloadAttemptError> {
    let mut cmd = crate::platform::background_command("curl");
    cmd.args([
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--connect-timeout",
        "15",
        "--max-time",
        "600",
        "--output",
    ])
    .arg(dest)
    .arg(url)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    apply_proxy_env(&mut cmd, proxy);

    let mut child = cmd.spawn().map_err(|e| {
        DownloadAttemptError::Startup(if is_zh() {
            format!("无法启动下载进程（{e}）")
        } else {
            format!("Could not start the download process ({e})")
        })
    })?;

    // 独立后台线程排空 stderr（上限 64 KiB），避免 curl 输出诊断信息塞满管道导致死锁。
    let stderr_pipe = child.stderr.take();
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(err) = stderr_pipe {
            let _ = err.take(64 * 1024).read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let mut last_reported = 0u64;
    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.join();
            let _ = fs::remove_file(dest);
            return Err(DownloadAttemptError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let stderr_buf = stderr_handle.join().unwrap_or_default();
                if !status.success() {
                    let _ = fs::remove_file(dest);
                    return Err(DownloadAttemptError::Failed {
                        exit_code: status.code(),
                        stderr: stderr_buf,
                    });
                }
                let final_size = fs::metadata(dest)
                    .map(|m| m.len())
                    .ok()
                    .or(expected_total)
                    .unwrap_or(0);
                on_progress(DownloadProgress {
                    downloaded: final_size,
                    total: expected_total.or(Some(final_size)),
                    percent: Some(100),
                    stage: DownloadStage::Downloading,
                });
                return Ok(());
            }
            Ok(None) => {
                let written = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
                if written != last_reported {
                    last_reported = written;
                    let percent = expected_total
                        .filter(|&t| t > 0)
                        .map(|total| ((written.saturating_mul(100)) / total).min(99) as u8);
                    on_progress(DownloadProgress {
                        downloaded: written,
                        total: expected_total,
                        percent,
                        stage: DownloadStage::Downloading,
                    });
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_handle.join();
                let _ = fs::remove_file(dest);
                return Err(DownloadAttemptError::Startup(if is_zh() {
                    format!("监控下载进程失败（{e}）")
                } else {
                    format!("Monitoring the download process failed ({e})")
                }));
            }
        }
    }
}

fn download_file_with_progress(
    url: &str,
    dest: &Path,
    expected_total: Option<u64>,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut impl FnMut(DownloadProgress),
) -> Result<(), String> {
    let attempts = build_proxy_attempts(detect_system_proxy_for_url(url), 3);
    let backoff = [Duration::from_millis(1000), Duration::from_millis(2000)];

    for (idx, proxy) in attempts.iter().enumerate() {
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = fs::remove_file(dest);
            return Err(download_cancelled().into());
        }
        let _ = fs::remove_file(dest);

        match download_file_once(
            url,
            dest,
            expected_total,
            proxy.as_deref(),
            cancel,
            on_progress,
        ) {
            Ok(()) => return Ok(()),
            Err(DownloadAttemptError::Cancelled) => return Err(download_cancelled().into()),
            Err(DownloadAttemptError::Startup(msg)) => return Err(msg),
            Err(DownloadAttemptError::Failed { exit_code, stderr }) => {
                let has_next = idx + 1 < attempts.len();
                if has_next && is_retryable_curl_failure(exit_code, &stderr) {
                    if !sleep_with_cancel(backoff[idx], Some(cancel)) {
                        return Err(download_cancelled().into());
                    }
                    continue;
                }
                return Err(if is_zh() {
                    format!(
                        "下载安装包失败（{}）",
                        summarize_curl_error(exit_code, &stderr)
                    )
                } else {
                    format!(
                        "Downloading the installer failed ({})",
                        summarize_curl_error(exit_code, &stderr)
                    )
                });
            }
        }
    }

    Err(tr("下载安装包失败", "Downloading the installer failed").into())
}

#[cfg(target_os = "macos")]
struct MountGuard(PathBuf);

#[cfg(target_os = "macos")]
impl Drop for MountGuard {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-quiet", "-force"])
            .arg(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "macos")]
static MOUNT_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "macos")]
fn extract_app_from_dmg(
    dmg_path: &Path,
    version_dir: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<PathBuf, String> {
    let seq = MOUNT_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let mount_dir = version_dir.join(format!("mount-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&mount_dir);
    fs::create_dir_all(&mount_dir).map_err(|e| {
        if is_zh() {
            format!("无法创建挂载目录（{e}）")
        } else {
            format!("Could not create the mount directory ({e})")
        }
    })?;

    let attach = Command::new("hdiutil")
        .args([
            "attach",
            "-nobrowse",
            "-readonly",
            "-noverify",
            "-noautoopen",
            "-mountpoint",
        ])
        .arg(&mount_dir)
        .arg(dmg_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if is_zh() {
                format!("无法挂载 DMG 镜像（{e}）")
            } else {
                format!("Could not mount the DMG image ({e})")
            }
        })?;
    if !attach.status.success() {
        let _ = fs::remove_dir_all(&mount_dir);
        let err = String::from_utf8_lossy(&attach.stderr);
        return Err(if is_zh() {
            format!("挂载 DMG 镜像失败（{}）", err.trim())
        } else {
            format!("Mounting the DMG image failed ({})", err.trim())
        });
    }
    let _guard = MountGuard(mount_dir.clone());

    if cancel.load(AtomicOrdering::Relaxed) {
        return Err(tr("已取消更新", "Update cancelled").into());
    }

    let source_app = mount_dir.join("GitHalo.app");
    if !source_app.is_dir() {
        return Err(tr(
            "DMG 镜像中未找到 GitHalo.app",
            "GitHalo.app was not found in the DMG image",
        )
        .into());
    }

    let staged_app = version_dir.join("GitHalo.app");
    if staged_app.exists() {
        fs::remove_dir_all(&staged_app).map_err(|e| {
            if is_zh() {
                format!("无法清理旧临时应用包（{e}）")
            } else {
                format!("Could not clean up the old temporary app bundle ({e})")
            }
        })?;
    }

    let copy = Command::new("ditto")
        .arg(&source_app)
        .arg(&staged_app)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if is_zh() {
                format!("无法解压应用包（{e}）")
            } else {
                format!("Could not extract the app bundle ({e})")
            }
        })?;
    if !copy.status.success() {
        let _ = fs::remove_dir_all(&staged_app);
        let err = String::from_utf8_lossy(&copy.stderr);
        return Err(if is_zh() {
            format!("提取 GitHalo.app 失败（{}）", err.trim())
        } else {
            format!("Extracting GitHalo.app failed ({})", err.trim())
        });
    }
    Ok(staged_app)
}

/// Code-signing requirement for a Developer ID app from our team.
///
/// `anchor apple generic` makes `codesign` check that the certificate chain ends at Apple's root,
/// so a self-signed certificate that merely copies our team ID and common name is rejected.
/// The two marker OIDs are those of Apple's Developer ID CA (6.2.6) and Developer ID
/// Application leaf certificates (6.1.13).
#[cfg(target_os = "macos")]
fn developer_id_requirement() -> String {
    format!(
        "=anchor apple generic \
         and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
         and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
         and certificate leaf[subject.OU] = \"{EXPECTED_TEAM_ID}\""
    )
}

#[cfg(target_os = "macos")]
fn verify_macos_app_signature(app_path: &Path) -> Result<(), String> {
    let verify = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R{}", developer_id_requirement()))
        .arg(app_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            if crate::i18n::is_zh() {
                format!("无法校验代码签名（{e}）")
            } else {
                format!("Could not check the code signature ({e})")
            }
        })?;
    if !verify.status.success() {
        let err = String::from_utf8_lossy(&verify.stderr);
        return Err(if crate::i18n::is_zh() {
            format!(
                "新版本代码签名校验失败，或签名证书不是本团队的 Developer ID，已中止安装以保障安全（{}）",
                err.trim()
            )
        } else {
            format!(
                "The update is not signed with this team's Developer ID, so it was not installed ({})",
                err.trim()
            )
        });
    }
    Ok(())
}

/// 判断当前进程是否正从某个 `.app/Contents/MacOS/<bin>` 运行且目标父目录可写。
#[cfg(target_os = "macos")]
pub fn detect_writable_running_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_bundle = contents_dir.parent()?.to_path_buf();
    if app_bundle.extension()?.to_str()? != "app" {
        return None;
    }
    // 排除位于只读卷（如直接从挂载的 DMG / AppTranslocation 运行）的场景
    let path_str = app_bundle.to_string_lossy();
    if path_str.starts_with("/Volumes/") || path_str.contains("/AppTranslocation/") {
        return None;
    }
    let parent = app_bundle.parent()?;
    let probe = parent.join(format!(".githalo-update-probe-{}", std::process::id()));
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        Some(app_bundle)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn spawn_macos_replace_and_relaunch(
    staged_app: &Path,
    target_app: &Path,
    dmg_path: &Path,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let pid = std::process::id();
    // 独立守护脚本：脱离主进程组并忽略 HUP；等待主进程退出（超时未退则绝不强行覆盖，改开 DMG）；
    // 原子备份原 .app -> 替换新 .app -> 失败自动回滚 -> 重启新版本。
    let script = r#"
trap '' HUP
PID="$1"
STAGED="$2"
TARGET="$3"
DMG="$4"
BACKUP="${TARGET}.githalo-backup-${PID}"

# 1. 等待当前 GitHalo 进程完全退出（最长 15 秒）
for _ in $(seq 1 150); do
  if ! kill -0 "$PID" 2>/dev/null; then
    break
  fi
  sleep 0.1
done

# 若主进程仍存活（例如用户取消退出或仍在关闭中），安全放弃覆盖并改为打开 DMG。
if kill -0 "$PID" 2>/dev/null; then
  open "$DMG"
  exit 1
fi

# 2. 原子备份当前版本并安装新版本
rm -rf "$BACKUP"
if mv "$TARGET" "$BACKUP"; then
  if ditto "$STAGED" "$TARGET"; then
    rm -rf "$BACKUP" "$STAGED" "$DMG"
    open "$TARGET"
    exit 0
  else
    rm -rf "$TARGET"
    mv "$BACKUP" "$TARGET"
    open "$TARGET"
    exit 1
  fi
else
  # 若无法移动目标应用，回退为打开 DMG 供用户手动拖入
  open "$DMG"
  exit 1
fi
"#;
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("githalo-updater")
        .arg(pid.to_string())
        .arg(staged_app)
        .arg(target_app)
        .arg(dmg_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| {
            if is_zh() {
                format!("无法启动更新安装守护进程（{e}）")
            } else {
                format!("Could not start the update installer helper ({e})")
            }
        })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 轻量零依赖 JSON 解析器（专为 GitHub Releases API 响应设计）
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    fn get(&self, key: &str) -> Option<&JsonValue> {
        let Self::Object(entries) = self else {
            return None;
        };
        entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(n) if *n >= 0.0 => Some(*n as u64),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > 64 {
            return Err(tr("JSON 嵌套层级过深", "JSON is nested too deeply").into());
        }
        match self.peek() {
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.parse_literal(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.parse_literal(b"null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(tr("JSON 格式无效", "Invalid JSON format").into()),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(tr("JSON 字面量无效", "Invalid JSON literal").into())
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.pos += 1;
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| tr("JSON 数字编码无效", "Invalid JSON number encoding"))?;
        slice
            .parse::<f64>()
            .map(JsonValue::Number)
            .map_err(|_| tr("JSON 数字格式无效", "Invalid JSON number format").into())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(tr(
                "期望 JSON 字符串起始引号",
                "Expected the opening quote of a JSON string",
            )
            .into());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or(tr("JSON 转义字符不完整", "Incomplete JSON escape sequence"))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let combined = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(combined) {
                                    out.push(ch);
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => {
                        return Err(tr(
                            "不支持的 JSON 转义字符",
                            "Unsupported JSON escape sequence",
                        )
                        .into());
                    }
                }
            } else {
                // 拷贝一段普通 UTF-8 切片（直到引号或反斜杠）
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'"'
                    && self.bytes[self.pos] != b'\\'
                {
                    self.pos += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| {
                    tr(
                        "JSON 字符串含非法 UTF-8",
                        "JSON string contains invalid UTF-8",
                    )
                })?;
                out.push_str(text);
            }
        }
        Err(tr("JSON 字符串未闭合", "Unterminated JSON string").into())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let hex = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or(tr("JSON \\u 转义长度不足", "JSON \\u escape is too short"))?;
        self.pos += 4;
        let text = std::str::from_utf8(hex)
            .map_err(|_| tr("JSON \\u 转义编码无效", "Invalid JSON \\u escape encoding"))?;
        u16::from_str_radix(text, 16).map_err(|_| {
            tr(
                "JSON \\u 转义十六进制无效",
                "Invalid JSON \\u escape hex digits",
            )
            .into()
        })
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // skip '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(tr("JSON 数组格式错误", "Invalid JSON array format").into()),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // skip '{'
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            let key = self.parse_string()?;
            if self.peek() != Some(b':') {
                return Err(tr("JSON 对象缺少冒号", "JSON object is missing a colon").into());
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            entries.push((key, value));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(tr("JSON 对象格式错误", "Invalid JSON object format").into()),
            }
        }
    }
}

pub fn parse_github_release_json(json: &str) -> Result<ReleaseInfo, String> {
    parse_release_for(json, std::env::consts::OS, std::env::consts::ARCH)
}

fn parse_release_for(json: &str, os: &str, arch: &str) -> Result<ReleaseInfo, String> {
    let mut parser = JsonParser::new(json);
    let root = parser.parse_value(0)?;

    if root.get("draft").and_then(JsonValue::as_bool) == Some(true) {
        return Err(tr("最新 Release 为草稿状态", "The latest release is a draft").into());
    }

    let tag_name = root
        .get("tag_name")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or(tr(
            "Release 响应缺少 tag_name 字段",
            "The release response has no tag_name field",
        ))?
        .to_owned();
    let version = SemVer::parse(&tag_name)
        .map(|v| v.display_clean())
        .unwrap_or_else(|| tag_name.trim_start_matches(['v', 'V']).to_owned());
    let name = root
        .get("name")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&tag_name)
        .to_owned();
    let notes = root
        .get("body")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let html_url = root
        .get("html_url")
        .and_then(JsonValue::as_str)
        .unwrap_or(RELEASES_PAGE_URL)
        .to_owned();
    let published_at = root
        .get("published_at")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut asset_url: Option<String> = None;
    let mut asset_name: Option<String> = None;
    let mut asset_size: Option<u64> = None;
    let mut sha256_url: Option<String> = None;

    if let Some(assets) = root.get("assets").and_then(JsonValue::as_array) {
        let mut fallback_dmg: Option<(String, String, Option<u64>)> = None;
        let mut sha_map: Vec<(String, String)> = Vec::new();
        let windows_archive = format!("githalo-{version}-windows-{arch}.zip");
        for asset in assets {
            let Some(aname) = asset.get("name").and_then(JsonValue::as_str) else {
                continue;
            };
            let Some(url) = asset
                .get("browser_download_url")
                .and_then(JsonValue::as_str)
            else {
                continue;
            };
            let size = asset.get("size").and_then(JsonValue::as_u64);
            let lower = aname.to_ascii_lowercase();
            if os == "windows" && matches!(arch, "x86_64" | "aarch64") && lower == windows_archive {
                asset_name = Some(aname.to_owned());
                asset_url = Some(url.to_owned());
                asset_size = size;
            } else if os == "macos" && lower.ends_with(".dmg") {
                let is_arm64_dmg = lower.contains("arm64") || lower.contains("aarch64");
                let is_x86_64_dmg =
                    lower.contains("x86_64") || lower.contains("amd64") || lower.contains("intel");
                let arch_match = match arch {
                    "aarch64" => is_arm64_dmg,
                    "x86_64" => is_x86_64_dmg,
                    _ => false,
                };
                if arch_match {
                    asset_name = Some(aname.to_owned());
                    asset_url = Some(url.to_owned());
                    asset_size = size;
                } else if !is_arm64_dmg && !is_x86_64_dmg && fallback_dmg.is_none() {
                    fallback_dmg = Some((aname.to_owned(), url.to_owned(), size));
                }
            } else if lower.ends_with(".sha256") {
                sha_map.push((lower, url.to_owned()));
            }
        }
        if asset_url.is_none()
            && let Some((aname, url, size)) = fallback_dmg
        {
            asset_name = Some(aname);
            asset_url = Some(url);
            asset_size = size;
        }
        // 严格按最终选中的安装包名精确匹配 `<dmg_name>.sha256`，防止跨架构误配校验值。
        if let Some(selected_name) = asset_name.as_deref() {
            let expected_sha_name = format!("{}.sha256", selected_name.to_ascii_lowercase());
            sha256_url = sha_map
                .into_iter()
                .find(|(name, _)| *name == expected_sha_name)
                .map(|(_, url)| url);
        }
        if os == "windows" && sha256_url.is_none() {
            asset_name = None;
            asset_url = None;
            asset_size = None;
        }
    }

    Ok(ReleaseInfo {
        version,
        tag_name,
        name,
        notes,
        html_url,
        published_at,
        asset_url,
        asset_name,
        asset_size,
        sha256_url,
    })
}

/// 将字节大小格式化为易读字符串（例如 `18.4 MB`）。
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_ordering_handle_tags_and_prereleases() {
        let v080 = SemVer::parse("v0.8.0").unwrap();
        let v081 = SemVer::parse("0.8.1").unwrap();
        let v081_beta = SemVer::parse("v0.8.1-beta.1").unwrap();
        let v0100 = SemVer::parse("v0.10.0").unwrap();

        assert!(v081 > v080);
        assert!(v081 > v081_beta);
        assert!(v081_beta > v080);
        assert!(v0100 > v081);
        assert_eq!(SemVer::parse("v0.8.0").unwrap().display_clean(), "0.8.0");
        assert!(SemVer::parse("not-a-version").is_none());
    }

    #[test]
    fn parses_github_release_json_with_assets_unicode_and_escapes() {
        let sample = r###"{
            "tag_name": "v0.8.1",
            "name": "GitHalo v0.8.1",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-11-28T09:00:00Z",
            "html_url": "https://github.com/chobitsX/githalo/releases/tag/v0.8.1",
            "body": "## 更新内容\r\n- 新增应用内自动更新 \u6d4b\u8bd5\n- 修复 \"引号\" 转义",
            "assets": [
                {
                    "name": "GitHalo-0.8.1-macos-arm64.dmg",
                    "size": 18874368,
                    "browser_download_url": "https://github.com/chobitsX/githalo/releases/download/v0.8.1/GitHalo-0.8.1-macos-arm64.dmg"
                },
                {
                    "name": "GitHalo-0.8.1-macos-arm64.dmg.sha256",
                    "size": 98,
                    "browser_download_url": "https://github.com/chobitsX/githalo/releases/download/v0.8.1/GitHalo-0.8.1-macos-arm64.dmg.sha256"
                }
            ]
        }"###;

        let outcome = evaluate_release_json(sample, "0.8.0").expect("valid release json");
        let CheckUpdateOutcome::Available(info) = outcome else {
            panic!("expected Available outcome");
        };
        assert_eq!(info.version, "0.8.1");
        let info = parse_release_for(sample, "macos", "aarch64").unwrap();
        assert_eq!(info.tag_name, "v0.8.1");
        assert!(info.notes.contains("测试"));
        assert!(info.notes.contains("\"引号\""));
        assert_eq!(
            info.asset_name.as_deref(),
            Some("GitHalo-0.8.1-macos-arm64.dmg")
        );
        assert_eq!(info.asset_size, Some(18_874_368));
        assert!(
            info.sha256_url
                .as_deref()
                .is_some_and(|u| u.ends_with(".sha256"))
        );

        let same = evaluate_release_json(sample, "0.8.1").expect("same version");
        assert_eq!(
            same,
            CheckUpdateOutcome::UpToDate {
                current: "0.8.1".into(),
                latest: "0.8.1".into()
            }
        );
    }

    #[test]
    fn auto_check_interval_respects_one_hour_cooldown() {
        assert_eq!(AUTO_CHECK_INTERVAL_SECS, 3600);
        assert!(should_auto_check(0, 1_000));
        assert!(!should_auto_check(
            10_000,
            10_000 + AUTO_CHECK_INTERVAL_SECS - 1
        ));
        assert!(should_auto_check(10_000, 10_000 + AUTO_CHECK_INTERVAL_SECS));
    }

    #[test]
    fn windows_update_requires_the_exact_platform_arch_version_and_checksum() {
        let zip = "GitHalo-0.9.0-windows-x86_64.zip";
        let arm = "GitHalo-0.9.0-windows-aarch64.zip";
        let json_with = |names: &[&str]| {
            let assets = names.iter().map(|name| format!(
                r#"{{"name":"{name}","browser_download_url":"https://example.test/{name}"}}"#
            )).collect::<Vec<_>>().join(",");
            format!(r#"{{"tag_name":"v0.9.0","assets":[{assets}]}}"#)
        };
        let checksum = format!("{zip}.sha256");
        let mixed = json_with(&["GitHalo-0.9.0-macos-arm64.dmg", arm, zip, &checksum]);
        let chosen = parse_release_for(&mixed, "windows", "x86_64").unwrap();
        assert_eq!(chosen.asset_name.as_deref(), Some(zip));
        assert!(chosen.sha256_url.unwrap().ends_with(&checksum));
        for (os, arch) in [
            ("windows", "aarch64"),
            ("windows", "x86"),
            ("linux", "x86_64"),
        ] {
            assert!(
                parse_release_for(&mixed, os, arch)
                    .unwrap()
                    .asset_url
                    .is_none()
            );
        }
        let old = json_with(&["GitHalo-0.8.0-windows-x86_64.zip", &checksum]);
        assert!(
            parse_release_for(&old, "windows", "x86_64")
                .unwrap()
                .asset_url
                .is_none()
        );
    }

    #[test]
    fn update_checksum_matches_the_published_sha256_test_vector() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("中文 试用.zip");
        std::fs::write(&archive, b"abc").unwrap();
        assert_eq!(
            compute_file_sha256(&archive).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn semver_prerelease_numeric_identifiers_compare_numerically() {
        let beta2 = SemVer::parse("1.0.0-beta.2").unwrap();
        let beta10 = SemVer::parse("1.0.0-beta.10").unwrap();
        let alpha = SemVer::parse("1.0.0-alpha").unwrap();
        let alpha1 = SemVer::parse("1.0.0-alpha.1").unwrap();
        let num = SemVer::parse("1.0.0-1").unwrap();

        assert!(beta10 > beta2, "beta.10 must be newer than beta.2");
        assert!(alpha1 > alpha, "longer prerelease must be newer");
        assert!(alpha > num, "alphanumeric identifier > numeric identifier");
    }

    #[test]
    fn validate_single_path_segment_rejects_traversal_and_hidden_names() {
        assert!(validate_single_path_segment("0.8.3", "版本号").is_ok());
        assert!(validate_single_path_segment("GitHalo-0.8.3-macos-arm64.dmg", "文件名").is_ok());
        assert!(validate_single_path_segment("../evil", "版本号").is_err());
        assert!(validate_single_path_segment("a/b", "文件名").is_err());
        assert!(validate_single_path_segment("a\\b", "文件名").is_err());
        assert!(validate_single_path_segment(".hidden", "文件名").is_err());
        assert!(validate_single_path_segment("", "版本号").is_err());
    }

    #[test]
    fn release_sha256_strictly_matches_selected_asset_name() {
        let json_missing_arm64_sha = r#"{
            "tag_name": "v0.9.0",
            "name": "GitHalo v0.9.0",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/chobitsX/githalo/releases/tag/v0.9.0",
            "body": "release",
            "assets": [
                {
                    "name": "GitHalo-0.9.0-macos-arm64.dmg",
                    "size": 1000,
                    "browser_download_url": "https://github.com/chobitsX/githalo/releases/download/v0.9.0/GitHalo-0.9.0-macos-arm64.dmg"
                },
                {
                    "name": "GitHalo-0.9.0-macos-x86_64.dmg",
                    "size": 1000,
                    "browser_download_url": "https://github.com/chobitsX/githalo/releases/download/v0.9.0/GitHalo-0.9.0-macos-x86_64.dmg"
                },
                {
                    "name": "GitHalo-0.9.0-macos-x86_64.dmg.sha256",
                    "size": 90,
                    "browser_download_url": "https://github.com/chobitsX/githalo/releases/download/v0.9.0/GitHalo-0.9.0-macos-x86_64.dmg.sha256"
                }
            ]
        }"#;
        let arm = parse_release_for(json_missing_arm64_sha, "macos", "aarch64").unwrap();
        assert_eq!(
            arm.asset_name.as_deref(),
            Some("GitHalo-0.9.0-macos-arm64.dmg")
        );
        assert_eq!(arm.sha256_url, None);
        let intel = parse_release_for(json_missing_arm64_sha, "macos", "x86_64").unwrap();
        assert!(
            intel
                .sha256_url
                .as_deref()
                .unwrap()
                .ends_with("x86_64.dmg.sha256")
        );
    }

    #[test]
    fn macos_update_never_falls_back_to_other_architecture_dmg() {
        let json_with = |names: &[&str]| {
            let assets = names
                .iter()
                .map(|name| {
                    format!(
                        r#"{{"name":"{name}","browser_download_url":"https://example.test/{name}"}}"#
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!(r#"{{"tag_name":"v0.9.4","assets":[{assets}]}}"#)
        };

        let arm_only = json_with(&[
            "GitHalo-0.9.4-macos-arm64.dmg",
            "GitHalo-0.9.4-macos-arm64.dmg.sha256",
        ]);
        assert!(
            parse_release_for(&arm_only, "macos", "x86_64")
                .unwrap()
                .asset_url
                .is_none()
        );

        let intel_only = json_with(&[
            "GitHalo-0.9.4-macos-x86_64.dmg",
            "GitHalo-0.9.4-macos-x86_64.dmg.sha256",
        ]);
        assert!(
            parse_release_for(&intel_only, "macos", "aarch64")
                .unwrap()
                .asset_url
                .is_none()
        );

        let both = json_with(&[
            "GitHalo-0.9.4-macos-arm64.dmg",
            "GitHalo-0.9.4-macos-arm64.dmg.sha256",
            "GitHalo-0.9.4-macos-x86_64.dmg",
            "GitHalo-0.9.4-macos-x86_64.dmg.sha256",
        ]);
        let arm_hit = parse_release_for(&both, "macos", "aarch64").unwrap();
        assert_eq!(
            arm_hit.asset_name.as_deref(),
            Some("GitHalo-0.9.4-macos-arm64.dmg")
        );
        assert!(
            arm_hit
                .sha256_url
                .as_deref()
                .unwrap()
                .ends_with("GitHalo-0.9.4-macos-arm64.dmg.sha256")
        );

        let intel_hit = parse_release_for(&both, "macos", "x86_64").unwrap();
        assert_eq!(
            intel_hit.asset_name.as_deref(),
            Some("GitHalo-0.9.4-macos-x86_64.dmg")
        );
        assert!(
            intel_hit
                .sha256_url
                .as_deref()
                .unwrap()
                .ends_with("GitHalo-0.9.4-macos-x86_64.dmg.sha256")
        );

        let universal = json_with(&[
            "GitHalo-0.9.4-macos-universal.dmg",
            "GitHalo-0.9.4-macos-universal.dmg.sha256",
        ]);
        for arch in ["aarch64", "x86_64"] {
            let hit = parse_release_for(&universal, "macos", arch).unwrap();
            assert_eq!(
                hit.asset_name.as_deref(),
                Some("GitHalo-0.9.4-macos-universal.dmg")
            );
            assert!(
                hit.sha256_url
                    .as_deref()
                    .unwrap()
                    .ends_with("GitHalo-0.9.4-macos-universal.dmg.sha256")
            );
        }
    }

    #[test]
    fn parses_macos_scutil_proxy_priority_and_exceptions() {
        let disabled = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : localhost
  }
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 0
}
"#;
        assert_eq!(parse_macos_scutil_proxy(disabled, "api.github.com"), None);

        let mixed = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : 127.*
    1 : *.internal.local
    2 : localhost
  }
  HTTPEnable : 1
  HTTPPort : 8080
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7891
  SOCKSProxy : 127.0.0.1
}
"#;
        assert_eq!(
            parse_macos_scutil_proxy(mixed, "api.github.com").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(parse_macos_scutil_proxy(mixed, "localhost"), None);
        assert_eq!(parse_macos_scutil_proxy(mixed, "127.0.0.1"), None);
        assert_eq!(parse_macos_scutil_proxy(mixed, "git.internal.local"), None);

        let socks_ipv6 = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : *.github.com
  }
  HTTPSEnable : 1
  HTTPSPort : 0
  HTTPSProxy : bad host
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : ::1
}
"#;
        assert_eq!(parse_macos_scutil_proxy(socks_ipv6, "api.github.com"), None);
        assert_eq!(
            parse_macos_scutil_proxy(socks_ipv6, "release-assets.githubusercontent.com").as_deref(),
            Some("socks5h://[::1]:1080")
        );
        assert_eq!(
            extract_url_host("https://api.github.com:443/repos/a/b"),
            Some("api.github.com")
        );
        assert_eq!(extract_url_host("https://[::1]:8443/path"), Some("::1"));
    }

    #[test]
    fn classifies_retryable_and_non_retryable_curl_failures() {
        assert!(is_retryable_curl_failure(
            Some(35),
            "curl: (35) LibreSSL SSL_connect: SSL_ERROR_SYSCALL in connection to api.github.com:443"
        ));
        assert!(is_retryable_curl_failure(Some(28), "Operation timed out"));
        assert!(is_retryable_curl_failure(Some(6), "Could not resolve host"));
        assert!(is_retryable_curl_failure(
            Some(7),
            "Failed to connect to 127.0.0.1 port 8403"
        ));
        assert!(is_retryable_curl_failure(
            Some(22),
            "The requested URL returned error: 503"
        ));
        assert!(is_retryable_curl_failure(
            None,
            "HTTP/2 stream 0 was not closed cleanly: connection reset by peer"
        ));

        assert!(!is_retryable_curl_failure(
            Some(22),
            "curl: (22) The requested URL returned error: 404"
        ));
        assert!(!is_retryable_curl_failure(
            Some(22),
            "curl: (22) The requested URL returned error: 403"
        ));
        assert!(!is_retryable_curl_failure(
            Some(22),
            "curl: (22) The requested URL returned error: 429"
        ));
        assert!(!is_retryable_curl_failure(Some(3), "URL malformed"));
    }

    #[test]
    fn summarizes_curl_errors_without_swallowing_details() {
        let tls = summarize_curl_error(
            Some(35),
            "curl: (35) LibreSSL SSL_connect:\n  SSL_ERROR_SYSCALL in connection to api.github.com:443",
        );
        assert!(tls.contains("TLS 连接被重置"));
        assert!(tls.contains("SSL_ERROR_SYSCALL"));
        assert!(!tls.contains('\n'));

        assert_eq!(summarize_curl_error(Some(28), ""), "网络请求超时");

        let long_msg = "x".repeat(220);
        let summary = summarize_curl_error(Some(56), &long_msg);
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() < 200);
    }

    #[test]
    fn build_proxy_attempts_falls_back_to_direct_after_proxy_retries() {
        assert_eq!(
            build_proxy_attempts(Some("http://127.0.0.1:7890".into()), 3),
            vec![
                Some("http://127.0.0.1:7890".into()),
                Some("http://127.0.0.1:7890".into()),
                None,
            ]
        );
        assert_eq!(build_proxy_attempts(None, 3), vec![None, None, None]);
        assert_eq!(
            build_proxy_attempts(Some("socks5h://127.0.0.1:1080".into()), 1),
            vec![Some("socks5h://127.0.0.1:1080".into())]
        );
        assert!(build_proxy_attempts(Some("http://p:1".into()), 0).is_empty());
    }
}
