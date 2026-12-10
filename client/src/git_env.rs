//! 全局与按项目隔离的高性能 Git 可执行文件路由与版本探测。
//!
//! - 进程内使用 `OnceLock<RwLock<CompiledGitRouting>>` 缓存预编译路径与最长前缀匹配规则，
//!   使 `git_command` / `bare_git_command` 热路径完全零磁盘 I/O。
//! - 同时兼容用户填写 Git 安装根目录（如 `/opt/homebrew`、`C:\Program Files\Git`）、
//!   `bin`/`cmd` 目录或直接指向 `git` / `git.exe` 可执行文件。

use crate::wsl::GitCommandExt as _;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{OnceLock, RwLock};

use crate::i18n::{AppPreferences, is_zh, tr};

/// 全局默认与按仓库根路径覆写的 Git 配置输入。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GitBinarySettings {
    pub default_git_path: String,
    pub repo_git_paths: BTreeMap<String, String>,
}

impl GitBinarySettings {
    pub fn from_preferences(prefs: &AppPreferences) -> Self {
        Self {
            default_git_path: prefs.git_path.clone(),
            repo_git_paths: prefs.repo_git_paths.clone(),
        }
    }
}

/// 异步探测到的 Git 版本及真实可执行文件位置。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitProbeResult {
    pub executable: PathBuf,
    pub version_line: String,
    pub is_system_default: bool,
}

/// 指定路径当前命中的项目级 Git 覆盖来源（含父仓库继承）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectiveGitOverride {
    pub matched_repo_root: String,
    pub configured_git_path: String,
    pub inherited: bool,
}

#[derive(Clone, Debug)]
struct CompiledOverrideEntry {
    match_key: Vec<OsString>,
    matched_repo_root: String,
    configured_git_path: String,
    executable: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct CompiledGitRouting {
    default_executable: Option<PathBuf>,
    overrides: Vec<CompiledOverrideEntry>,
}

impl CompiledGitRouting {
    pub fn apply(self) {
        let mut guard = routing_lock()
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        *guard = self;
    }
}

static ROUTING: OnceLock<RwLock<CompiledGitRouting>> = OnceLock::new();

fn routing_lock() -> &'static RwLock<CompiledGitRouting> {
    ROUTING.get_or_init(|| RwLock::new(CompiledGitRouting::default()))
}

/// Initialize the routing snapshot before serving repository requests.
pub fn apply_settings(settings: &GitBinarySettings) {
    compile_settings(settings).apply();
}

/// Resolve native executables and aliases away from the UI thread.
pub fn compile_settings(settings: &GitBinarySettings) -> CompiledGitRouting {
    let default_executable = compile_configured_path(&settings.default_git_path);
    let mut overrides = Vec::new();
    for (repo_raw, git_raw) in &settings.repo_git_paths {
        if repo_raw.trim().is_empty() {
            continue;
        }
        let distro = crate::wsl::distro_for_path(Path::new(repo_raw));
        let executable = if let Some(distro) = distro {
            match crate::wsl::resolve_wsl_git_program(distro, git_raw) {
                Ok(Some(linux_git)) => PathBuf::from(linux_git),
                _ => continue,
            }
        } else {
            let Some(exe) = compile_configured_path(git_raw) else {
                continue;
            };
            exe
        };
        let expanded_repo = expand_tilde(if distro.is_some() {
            repo_raw
        } else {
            repo_raw.trim()
        });
        let lexical_key = normalize_match_key(&expanded_repo);
        if !lexical_key.is_empty() {
            overrides.push(CompiledOverrideEntry {
                match_key: lexical_key.clone(),
                matched_repo_root: repo_raw.clone(),
                configured_git_path: git_raw.trim().to_owned(),
                executable: executable.clone(),
            });
        }
        // 在 macOS `/var` -> `/private/var` 等符号链接目录场景下同时登记真实规范化键，
        // 使热路径零 I/O 词法匹配即可命中。
        // WSL registrations already store the canonical path. Opening the share
        // here can start a stopped distribution just to compile preferences.
        if distro.is_none()
            && let Ok(canonical_repo) = fs::canonicalize(&expanded_repo)
        {
            let canonical_key = normalize_match_key(&canonical_repo);
            if !canonical_key.is_empty() && canonical_key != lexical_key {
                overrides.push(CompiledOverrideEntry {
                    match_key: canonical_key,
                    matched_repo_root: repo_raw.clone(),
                    configured_git_path: git_raw.trim().to_owned(),
                    executable,
                });
            }
        }
    }
    // 按组件深度降序排列，保证最深子仓库精确覆盖优先于父仓库继承。
    overrides.sort_by(|a, b| {
        b.match_key
            .len()
            .cmp(&a.match_key.len())
            .then_with(|| a.matched_repo_root.cmp(&b.matched_repo_root))
    });

    CompiledGitRouting {
        default_executable,
        overrides,
    }
}

/// 仅供集成测试使用：仅重置特定测试仓库的覆盖条目，保留其他条目以免干扰并发测试。
pub fn set_test_repo_override(repo_root: &Path, git_path: Option<&Path>) {
    let key = normalize_match_key(
        &fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf()),
    );
    let lexical_key = normalize_match_key(repo_root);
    let mut guard = routing_lock()
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    guard
        .overrides
        .retain(|entry| entry.match_key != key && entry.match_key != lexical_key);
    if let Some(git_exe) = git_path {
        let root_str = repo_root.to_string_lossy().into_owned();
        let git_str = git_exe.to_string_lossy().into_owned();
        if !lexical_key.is_empty() {
            guard.overrides.push(CompiledOverrideEntry {
                match_key: lexical_key.clone(),
                matched_repo_root: root_str.clone(),
                configured_git_path: git_str.clone(),
                executable: git_exe.to_path_buf(),
            });
        }
        if !key.is_empty() && key != lexical_key {
            guard.overrides.push(CompiledOverrideEntry {
                match_key: key,
                matched_repo_root: root_str,
                configured_git_path: git_str,
                executable: git_exe.to_path_buf(),
            });
        }
        guard.overrides.sort_by(|a, b| {
            b.match_key
                .len()
                .cmp(&a.match_key.len())
                .then_with(|| a.matched_repo_root.cmp(&b.matched_repo_root))
        });
    }
}

/// 解析后的 Git 命令执行目标（供单测与路由复用）。
#[cfg(any(windows, test))]
#[derive(Clone, Debug, Eq, PartialEq)]
enum ResolvedGitTarget {
    Native(Option<PathBuf>),
    Wsl {
        distro: String,
        program: Option<String>,
    },
}

#[cfg(any(windows, test))]
fn resolve_git_target_from(routing: &CompiledGitRouting, path: Option<&Path>) -> ResolvedGitTarget {
    if let Some(target_path) = path
        && let Some(distro) = crate::wsl::distro_for_path(target_path)
    {
        // WSL2 仓库绝不继承 Windows 全局 default_executable（如 git.exe），
        // 仅应用针对该 WSL 仓库或父目录显式配置的 Linux Git 覆盖。
        let override_prog = if routing.overrides.is_empty() {
            None
        } else {
            let key = normalize_match_key(target_path);
            find_matching_override(&routing.overrides, &key)
                .map(|hit| hit.executable.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
        };
        return ResolvedGitTarget::Wsl {
            distro: distro.to_owned(),
            program: override_prog,
        };
    }
    let resolved = path
        .filter(|_| !routing.overrides.is_empty())
        .and_then(|target_path| {
            let key = normalize_match_key(target_path);
            find_matching_override(&routing.overrides, &key).map(|hit| hit.executable.clone())
        })
        .or_else(|| routing.default_executable.clone());
    ResolvedGitTarget::Native(resolved)
}

#[cfg(windows)]
fn resolve_git_target(path: Option<&Path>) -> ResolvedGitTarget {
    let guard = routing_lock()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    resolve_git_target_from(&guard, path)
}

/// 根据仓库路径选择匹配的 Git 可执行文件并构建隐藏窗口的 [`Command`]。
///
/// 在 Windows 上，当 `path` 指向 WSL2 发行版（`\\wsl.localhost\<distro>\...` / `\\wsl$\<distro>\...`）时，
/// 自动通过 `wsl.exe -d <distro> --cd / --exec <git>` 在发行版内原生执行 Git。
pub(crate) fn command_for_path(path: Option<&Path>) -> Command {
    #[cfg(windows)]
    let resolved = match resolve_git_target(path) {
        ResolvedGitTarget::Wsl { distro, program } => {
            return crate::wsl::wsl_git_command(&distro, program.as_deref());
        }
        ResolvedGitTarget::Native(exe) => exe,
    };
    #[cfg(not(windows))]
    let resolved = resolve_from_cache(path);

    match resolved {
        Some(exe) => {
            let mut cmd = crate::platform::background_command(&exe);
            apply_git_path(&mut cmd, exe.parent());
            cmd
        }
        None => {
            let mut cmd = crate::platform::background_command("git");
            apply_git_path(&mut cmd, None);
            cmd
        }
    }
}

/// Look up a registered worktree's override without touching the filesystem.
pub fn effective_override_for(path: &Path) -> Option<EffectiveGitOverride> {
    let guard = routing_lock()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    if guard.overrides.is_empty() {
        return None;
    }
    let query_key = normalize_match_key(path);
    let matched = find_matching_override(&guard.overrides, &query_key)?;
    Some(EffectiveGitOverride {
        matched_repo_root: matched.matched_repo_root.clone(),
        configured_git_path: matched.configured_git_path.clone(),
        inherited: matched.match_key != query_key,
    })
}

/// Return the preference keys for explicit overrides of this registered root.
pub fn explicit_override_roots(path: &Path) -> Vec<String> {
    let query_key = normalize_match_key(path);
    let guard = routing_lock()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    guard
        .overrides
        .iter()
        .filter(|entry| entry.match_key == query_key)
        .map(|entry| entry.matched_repo_root.clone())
        .collect()
}

/// 解析用户输入的 Git 安装目录或可执行文件路径。
///
/// - 空字符串返回 `Ok(None)`，表示使用系统 `PATH` 中的默认 `git`。
/// - 目录会按平台约定探测常见子路径（如 `bin/git`、`cmd/git.exe`）。
pub fn resolve_git_executable(raw: &str) -> Result<Option<PathBuf>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = expand_tilde(trimmed);
    let meta = fs::metadata(&path).map_err(|_| {
        if crate::i18n::is_zh() {
            if is_zh() {
                format!("路径不存在或无法访问：{}", path.display())
            } else {
                format!(
                    "Path does not exist or is not accessible: {}",
                    path.display()
                )
            }
        } else {
            format!(
                "Path does not exist or cannot be accessed: {}",
                path.display()
            )
        }
    })?;

    if meta.is_file() {
        validate_executable_file(&path, &meta)?;
        return Ok(Some(fs::canonicalize(&path).unwrap_or(path)));
    }

    if meta.is_dir() {
        for candidate in dir_candidates() {
            let full = path.join(candidate);
            if let Ok(cand_meta) = fs::metadata(&full)
                && cand_meta.is_file()
                && validate_executable_file(&full, &cand_meta).is_ok()
            {
                return Ok(Some(fs::canonicalize(&full).unwrap_or(full)));
            }
        }
        return Err(if crate::i18n::is_zh() {
            if is_zh() {
                format!("未在目录 {} 下找到可执行的 Git 程序", path.display())
            } else {
                format!("No runnable Git program found in folder {}", path.display())
            }
        } else {
            format!("No executable Git binary found under {}", path.display())
        });
    }

    Err(if crate::i18n::is_zh() {
        if is_zh() {
            format!("无效的 Git 路径：{}", path.display())
        } else {
            format!("Invalid Git path: {}", path.display())
        }
    } else {
        format!("Invalid Git path: {}", path.display())
    })
}

/// 在后台线程中解析并执行 `<git> --version` 校验，绝不在 UI 主线程调用。
pub fn probe_git_executable(raw: &str) -> Result<GitProbeResult, String> {
    probe_git_executable_for_repo(None, raw)
}

/// 面向全局或特定仓库（含 Windows WSL2 仓库）异步探测 Git 版本。
///
/// 当 `repo_root` 位于 WSL2 发行版时，留空将自动探测该发行版内的默认 `git`，
/// 填写 Linux 路径或同发行版 UNC 路径则在对应发行版内执行 `--version` 校验。
pub fn probe_git_executable_for_repo(
    repo_root: Option<&Path>,
    raw: &str,
) -> Result<GitProbeResult, String> {
    if let Some(distro) = repo_root.and_then(crate::wsl::distro_for_path) {
        return probe_wsl_git_executable(distro, raw);
    }

    let resolved = resolve_git_executable(raw)?;
    let is_system_default = resolved.is_none();
    let program = resolved.clone().unwrap_or_else(|| PathBuf::from("git"));

    let mut cmd = crate::platform::background_command(&program);
    let prepend_dir = (!is_system_default).then(|| program.parent()).flatten();
    apply_git_path(&mut cmd, prepend_dir);
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .arg("--version");

    let output = cmd.git_output().map_err(|err| {
        if crate::i18n::is_zh() {
            if is_zh() {
                format!("无法执行 Git（{err}）")
            } else {
                format!("Could not run Git ({err})")
            }
        } else {
            format!("Failed to execute Git ({err})")
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            tr(
                tr(
                    "所选程序运行 --version 失败",
                    "The selected program failed to run --version",
                ),
                "Selected program failed when running --version",
            )
            .to_owned()
        } else {
            format!("{} ({detail})", tr("运行 Git 失败", "Git execution failed"))
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let version_line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned();
    if !version_line.to_ascii_lowercase().contains("git version") {
        return Err(if crate::i18n::is_zh() {
            if is_zh() {
                format!("该程序未返回有效的 Git 版本信息（输出：{version_line}）")
            } else {
                format!(
                    "This program did not return valid Git version information (output: {version_line})"
                )
            }
        } else {
            format!("Executable did not report a valid Git version ({version_line})")
        });
    }

    let executable = if is_system_default {
        locate_system_git().unwrap_or(program)
    } else {
        program
    };

    Ok(GitProbeResult {
        executable,
        version_line,
        is_system_default,
    })
}

fn probe_wsl_git_executable(distro: &str, raw: &str) -> Result<GitProbeResult, String> {
    let resolved = crate::wsl::resolve_wsl_git_program(distro, raw)?;
    let is_system_default = resolved.is_none();
    let program = resolved.unwrap_or_else(|| "git".to_owned());

    let mut cmd = crate::wsl::wsl_git_command(distro, Some(&program));
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .arg("--version");

    let mut output = cmd.git_output().map_err(|err| {
        if crate::i18n::is_zh() {
            format!("无法在 WSL2（{distro}）中执行 Git（{err}）")
        } else {
            format!("Failed to execute Git in WSL2 ({distro}) ({err})")
        }
    })?;
    crate::wsl::normalize_failure_output(&mut output);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            if crate::i18n::is_zh() {
                format!("WSL2（{distro}）中运行 {program} --version 失败")
            } else {
                format!("Running {program} --version failed in WSL2 ({distro})")
            }
        } else if crate::i18n::is_zh() {
            format!("WSL2（{distro}）运行 Git 失败（{detail}）")
        } else {
            format!("Git execution failed in WSL2 ({distro}) ({detail})")
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let version_line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_owned();
    if !version_line.to_ascii_lowercase().contains("git version") {
        return Err(if crate::i18n::is_zh() {
            format!("WSL2（{distro}）中该程序未返回有效的 Git 版本信息（输出：{version_line}）")
        } else {
            format!(
                "Executable in WSL2 ({distro}) did not report a valid Git version ({version_line})"
            )
        });
    }

    let located = if is_system_default {
        crate::wsl::locate_wsl_git(distro, &program).unwrap_or(program)
    } else {
        program
    };

    Ok(GitProbeResult {
        executable: PathBuf::from(located),
        version_line,
        is_system_default,
    })
}

fn compile_configured_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match resolve_git_executable(trimmed) {
        Ok(Some(exe)) => Some(exe),
        Ok(None) => None,
        // 配置非空但路径临时不可达时保留用户显式目标，避免静默混用系统其他 Git 版本。
        Err(_) => Some(expand_tilde(trimmed)),
    }
}

#[cfg(not(windows))]
fn resolve_from_cache(path: Option<&Path>) -> Option<PathBuf> {
    let guard = routing_lock()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(target_path) = path
        && !guard.overrides.is_empty()
    {
        let key = normalize_match_key(target_path);
        if let Some(hit) = find_matching_override(&guard.overrides, &key) {
            return Some(hit.executable.clone());
        }
    }
    guard.default_executable.clone()
}

fn find_matching_override<'a>(
    entries: &'a [CompiledOverrideEntry],
    query_key: &[OsString],
) -> Option<&'a CompiledOverrideEntry> {
    if query_key.is_empty() {
        return None;
    }
    entries.iter().find(|entry| {
        !entry.match_key.is_empty()
            && query_key.len() >= entry.match_key.len()
            && query_key[..entry.match_key.len()] == entry.match_key[..]
    })
}

fn normalize_match_key(path: &Path) -> Vec<OsString> {
    // 统一 WSL2 各种 UNC 变体（`\\wsl.localhost`、`\\wsl$`、`\\?\UNC\wsl.localhost`）为稳定匹配键，
    // 保证同一发行版内的父目录继承与项目覆盖不受 UNC 前缀差异影响。
    if let Some(wsl) = crate::wsl::parse_wsl_path(path) {
        let mut parts = vec![
            OsString::from("__wsl__"),
            OsString::from(wsl.distro.to_ascii_lowercase()),
        ];
        for seg in wsl.linux_path.split('/').filter(|s| !s.is_empty()) {
            parts.push(OsString::from(seg));
        }
        return parts;
    }

    let mut parts: Vec<OsString> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                let raw = prefix.as_os_str().to_string_lossy();
                let stripped = raw
                    .strip_prefix(r"\\?\UNC\")
                    .map(|s| format!(r"\\{s}"))
                    .or_else(|| raw.strip_prefix(r"\\?\").map(ToOwned::to_owned))
                    .unwrap_or_else(|| raw.into_owned());
                parts.push(normalize_component(OsStr::new(&stripped)));
            }
            Component::RootDir => {
                parts.push(OsString::from("/"));
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(last) if last != "/" && last != "..") {
                    parts.pop();
                } else if !parts.iter().any(|p| p == "/") {
                    parts.push(OsString::from(".."));
                }
            }
            Component::Normal(seg) => {
                parts.push(normalize_component(seg));
            }
        }
    }
    parts
}

fn normalize_component(seg: &OsStr) -> OsString {
    #[cfg(windows)]
    {
        OsString::from(seg.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        seg.to_os_string()
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix(r"~\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

fn dir_candidates() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &[
            "cmd/git.exe",
            "bin/git.exe",
            "mingw64/bin/git.exe",
            "mingw32/bin/git.exe",
            "usr/bin/git.exe",
            "git.exe",
        ]
    }
    #[cfg(not(windows))]
    {
        &["bin/git", "git", "usr/bin/git", "libexec/git-core/git"]
    }
}

fn validate_executable_file(path: &Path, meta: &fs::Metadata) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(if crate::i18n::is_zh() {
                if is_zh() {
                    format!("文件不具备可执行权限：{}", path.display())
                } else {
                    format!("File is not executable: {}", path.display())
                }
            } else {
                format!("File is not executable: {}", path.display())
            });
        }
    }
    #[cfg(windows)]
    {
        let _ = meta;
        let is_exe = path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
            ext.eq_ignore_ascii_case("exe")
                || ext.eq_ignore_ascii_case("cmd")
                || ext.eq_ignore_ascii_case("bat")
        });
        if !is_exe {
            return Err(if crate::i18n::is_zh() {
                if is_zh() {
                    format!("Windows 下请选择 git.exe 可执行文件：{}", path.display())
                } else {
                    format!(
                        "On Windows, choose the git.exe executable: {}",
                        path.display()
                    )
                }
            } else {
                format!("Please select git.exe on Windows: {}", path.display())
            });
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (path, meta);
    Ok(())
}

static FALLBACK_PATH_DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();

#[cfg(unix)]
const DEFAULT_UNIX_EXEC_PATH: &str = if cfg!(target_env = "musl") {
    "/usr/local/bin:/bin:/usr/bin"
} else if cfg!(target_env = "gnu") {
    "/bin:/usr/bin"
} else {
    "/usr/bin:/bin"
};

/// 返回平台常见的补充工具目录（仅探测一次并过滤实际存在的目录），
/// 解决 macOS / Linux GUI 进程继承精简 `PATH` 导致找不到 `git-lfs` 等子工具的问题。
fn fallback_path_dirs() -> &'static [PathBuf] {
    FALLBACK_PATH_DIRS
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            let mut candidates: Vec<PathBuf> = [
                "/opt/homebrew/bin",
                "/opt/homebrew/sbin",
                "/usr/local/bin",
                "/usr/local/sbin",
                "/opt/local/bin",
                "/opt/local/sbin",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect();

            #[cfg(all(unix, not(target_os = "macos")))]
            let mut candidates: Vec<PathBuf> = vec![PathBuf::from("/usr/local/bin")];

            #[cfg(unix)]
            if let Some(home) = dirs::home_dir() {
                candidates.push(home.join(".local/bin"));
            }

            #[cfg(not(unix))]
            let candidates: Vec<PathBuf> = Vec::new();

            candidates.into_iter().filter(|dir| dir.is_dir()).collect()
        })
        .as_slice()
}

/// 构造子进程 `PATH`：优先前置显式 Git 所在目录，保留现有 `PATH` 顺序，
/// 并在末尾补充缺失的平台工具目录；若无需变更则返回 `None`。
fn build_git_path(
    existing: Option<&OsStr>,
    prepend_dir: Option<&Path>,
    fallback_dirs: &[PathBuf],
) -> Option<OsString> {
    // 显式写入子进程 PATH 会覆盖 execvp 在 PATH 缺失时的默认搜索路径。
    #[cfg(unix)]
    let existing = existing.or(Some(OsStr::new(DEFAULT_UNIX_EXEC_PATH)));

    let prepend = prepend_dir.filter(|p| !p.as_os_str().is_empty());
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut changed = false;

    if let Some(dir) = prepend {
        paths.push(dir.to_path_buf());
        changed = true;
    }

    if let Some(current) = existing {
        for item in std::env::split_paths(current) {
            if !item.as_os_str().is_empty() && !paths.iter().any(|seen| seen == &item) {
                paths.push(item);
            }
        }
    }

    for dir in fallback_dirs {
        if !dir.as_os_str().is_empty() && !paths.iter().any(|seen| seen == dir) {
            paths.push(dir.clone());
            changed = true;
        }
    }

    if !changed {
        return None;
    }
    std::env::join_paths(paths).ok()
}

fn apply_git_path(cmd: &mut Command, prepend_dir: Option<&Path>) {
    let existing = std::env::var_os("PATH");
    if let Some(joined) = build_git_path(existing.as_deref(), prepend_dir, fallback_path_dirs()) {
        cmd.env("PATH", joined);
    }
}

fn locate_system_git() -> Option<PathBuf> {
    let locator = if cfg!(windows) { "where" } else { "which" };
    let mut cmd = crate::platform::background_command(locator);
    apply_git_path(&mut cmd, None);
    let output = cmd.arg("git").stdin(Stdio::null()).git_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_fake_git(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "#!/bin/sh\necho 'git version 2.99.0'\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn resolve_git_executable_supports_empty_file_and_directory_detection() {
        assert_eq!(resolve_git_executable("").unwrap(), None);
        assert_eq!(resolve_git_executable("   ").unwrap(), None);

        let dir = tempfile::tempdir().unwrap();
        let install_root = dir.path().join("custom-git");
        #[cfg(windows)]
        let exe_path = install_root.join("cmd/git.exe");
        #[cfg(not(windows))]
        let exe_path = install_root.join("bin/git");
        create_fake_git(&exe_path);

        let from_dir = resolve_git_executable(install_root.to_str().unwrap())
            .unwrap()
            .unwrap();
        let from_file = resolve_git_executable(exe_path.to_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(from_dir, fs::canonicalize(&exe_path).unwrap());
        assert_eq!(from_file, from_dir);

        let missing = dir.path().join("does-not-exist");
        assert!(resolve_git_executable(missing.to_str().unwrap()).is_err());

        let empty_dir = dir.path().join("empty-dir");
        fs::create_dir_all(&empty_dir).unwrap();
        assert!(resolve_git_executable(empty_dir.to_str().unwrap()).is_err());
    }

    #[test]
    fn longest_prefix_override_and_boundary_matching_work() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let parent_repo = root.join("workspace/suite");
        let child_repo = parent_repo.join("packages/web");
        let sibling_repo = root.join("workspace/suite2");
        fs::create_dir_all(&child_repo).unwrap();
        fs::create_dir_all(&sibling_repo).unwrap();

        #[cfg(windows)]
        let (p_git, c_git) = (
            root.join("git-a/cmd/git.exe"),
            root.join("git-b/bin/git.exe"),
        );
        #[cfg(not(windows))]
        let (p_git, c_git) = (root.join("git-a/bin/git"), root.join("git-b/bin/git"));
        create_fake_git(&p_git);
        create_fake_git(&c_git);

        let mut entries = vec![
            CompiledOverrideEntry {
                match_key: normalize_match_key(&child_repo),
                matched_repo_root: child_repo.to_string_lossy().into_owned(),
                configured_git_path: c_git.to_string_lossy().into_owned(),
                executable: c_git.clone(),
            },
            CompiledOverrideEntry {
                match_key: normalize_match_key(&parent_repo),
                matched_repo_root: parent_repo.to_string_lossy().into_owned(),
                configured_git_path: p_git.to_string_lossy().into_owned(),
                executable: p_git.clone(),
            },
        ];
        entries.sort_by_key(|a| std::cmp::Reverse(a.match_key.len()));

        // 子仓库命中最深层覆盖，不被父仓库截胡。
        let child_hit =
            find_matching_override(&entries, &normalize_match_key(&child_repo)).unwrap();
        assert_eq!(child_hit.executable, c_git);

        // 父仓库下的另一未单独配置目录继承父仓库覆盖。
        let inherited_sub = parent_repo.join("packages/api");
        let parent_hit =
            find_matching_override(&entries, &normalize_match_key(&inherited_sub)).unwrap();
        assert_eq!(parent_hit.executable, p_git);

        // 名前缀相似的兄弟目录 `suite2` 绝不能误命中 `suite`。
        assert!(find_matching_override(&entries, &normalize_match_key(&sibling_repo)).is_none());
    }

    #[test]
    fn probes_system_git_version() {
        let res = probe_git_executable("").expect("system git should be runnable");
        assert!(res.is_system_default);
        assert!(
            res.version_line
                .to_ascii_lowercase()
                .contains("git version")
        );
    }

    #[cfg(unix)]
    #[test]
    fn build_git_path_keeps_default_search_paths_when_path_is_unset() {
        let fallback = PathBuf::from("/example/helpers/bin");
        let augmented = build_git_path(None, None, std::slice::from_ref(&fallback)).unwrap();
        let paths: Vec<_> = std::env::split_paths(&augmented).collect();
        let (last, system_dirs) = paths.split_last().unwrap();

        assert_eq!(last, &fallback);
        assert!(
            system_dirs.contains(&PathBuf::from("/usr/bin")),
            "{paths:?}"
        );
        assert!(system_dirs.contains(&PathBuf::from("/bin")), "{paths:?}");
        assert!(build_git_path(None, None, &[]).is_none());
    }

    #[test]
    fn build_git_path_appends_missing_fallbacks_without_overriding_existing_order() {
        let existing = std::env::join_paths([Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
        let fallbacks = vec![
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
        ];

        // 默认系统 Git：保留原 PATH 顺序，仅在末尾追加缺失的平台工具目录（如 Homebrew）。
        let augmented = build_git_path(Some(&existing), None, &fallbacks).unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&augmented).collect();
        assert_eq!(
            parts,
            vec![
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );

        // 所有补充目录均已存在且无前置目录时返回 None，避免重复覆盖 PATH。
        assert!(build_git_path(Some(&augmented), None, &fallbacks).is_none());

        // 指定自定义 Git 目录时前置该目录，同时仍保留补充目录。
        let with_prepend = build_git_path(
            Some(&existing),
            Some(Path::new("/custom/git/bin")),
            &fallbacks,
        )
        .unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&with_prepend).collect();
        assert_eq!(
            parts,
            vec![
                PathBuf::from("/custom/git/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
    }

    #[test]
    fn wsl_routing_isolates_windows_global_git_and_matches_across_unc_styles() {
        let mut overrides = vec![
            CompiledOverrideEntry {
                match_key: normalize_match_key(Path::new(r"\\wsl.localhost\Ubuntu\home\alice\ws")),
                matched_repo_root: r"\\wsl.localhost\Ubuntu\home\alice\ws".to_owned(),
                configured_git_path: "/usr/local/bin/git".to_owned(),
                executable: PathBuf::from("/usr/local/bin/git"),
            },
            CompiledOverrideEntry {
                match_key: normalize_match_key(Path::new(
                    r"\\wsl.localhost\Ubuntu\home\alice\ws\special",
                )),
                matched_repo_root: r"\\wsl.localhost\Ubuntu\home\alice\ws\special".to_owned(),
                configured_git_path: "/opt/git/bin/git".to_owned(),
                executable: PathBuf::from("/opt/git/bin/git"),
            },
        ];
        overrides.sort_by_key(|a| std::cmp::Reverse(a.match_key.len()));

        let routing = CompiledGitRouting {
            default_executable: Some(PathBuf::from(r"C:\Program Files\Git\cmd\git.exe")),
            overrides,
        };

        // 未配置覆盖的 WSL 仓库绝不继承 Windows 全局 git.exe，而是自动使用发行版默认 git。
        assert_eq!(
            resolve_git_target_from(&routing, Some(Path::new(r"\\wsl.localhost\Debian\srv\app")),),
            ResolvedGitTarget::Wsl {
                distro: "Debian".to_owned(),
                program: None,
            }
        );

        // 通过 `\\?\UNC\wsl$\Ubuntu\...` 访问时也能命中 `\\wsl.localhost\Ubuntu\...` 登记的父目录覆盖。
        assert_eq!(
            resolve_git_target_from(
                &routing,
                Some(Path::new(r"\\?\UNC\wsl$\Ubuntu\home\alice\ws\pkg-a")),
            ),
            ResolvedGitTarget::Wsl {
                distro: "Ubuntu".to_owned(),
                program: Some("/usr/local/bin/git".to_owned()),
            }
        );

        // 最深子目录覆盖优先于父目录覆盖。
        assert_eq!(
            resolve_git_target_from(
                &routing,
                Some(Path::new(r"\\wsl.localhost\Ubuntu\home\alice\ws\special")),
            ),
            ResolvedGitTarget::Wsl {
                distro: "Ubuntu".to_owned(),
                program: Some("/opt/git/bin/git".to_owned()),
            }
        );

        // 普通 Windows 仓库仍然正常继承全局 default_executable。
        assert_eq!(
            resolve_git_target_from(&routing, Some(Path::new(r"D:\code\normal-repo"))),
            ResolvedGitTarget::Native(Some(PathBuf::from(r"C:\Program Files\Git\cmd\git.exe")))
        );
    }

    #[test]
    fn wsl_settings_keep_whitespace_significant_in_repository_keys() {
        let repo = r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo ";
        let routing = compile_settings(&GitBinarySettings {
            repo_git_paths: BTreeMap::from([(repo.to_owned(), "/opt/git/bin/git".to_owned())]),
            ..GitBinarySettings::default()
        });
        assert_eq!(
            resolve_git_target_from(&routing, Some(Path::new(r"\\wsl$\Ubuntu\home\alice\repo "))),
            ResolvedGitTarget::Wsl {
                distro: "Ubuntu".to_owned(),
                program: Some("/opt/git/bin/git".to_owned()),
            }
        );
        assert_eq!(
            resolve_git_target_from(&routing, Some(Path::new(r"\\wsl$\Ubuntu\home\alice\repo"))),
            ResolvedGitTarget::Wsl {
                distro: "Ubuntu".to_owned(),
                program: None,
            }
        );
    }
}
