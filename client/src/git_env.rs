//! 全局与按项目隔离的高性能 Git 可执行文件路由与版本探测。
//!
//! - 进程内使用 `OnceLock<RwLock<CompiledGitRouting>>` 缓存预编译路径与最长前缀匹配规则，
//!   使 `git_command` / `bare_git_command` 热路径完全零磁盘 I/O。
//! - 同时兼容用户填写 Git 安装根目录（如 `/opt/homebrew`、`C:\Program Files\Git`）、
//!   `bin`/`cmd` 目录或直接指向 `git` / `git.exe` 可执行文件。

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
struct CompiledGitRouting {
    default_executable: Option<PathBuf>,
    overrides: Vec<CompiledOverrideEntry>,
}

static ROUTING: OnceLock<RwLock<CompiledGitRouting>> = OnceLock::new();

fn routing_lock() -> &'static RwLock<CompiledGitRouting> {
    ROUTING.get_or_init(|| RwLock::new(CompiledGitRouting::default()))
}

/// 将用户配置编译并刷新至进程内只读路由快照；仅在启动或设置保存时调用。
pub fn apply_settings(settings: &GitBinarySettings) {
    let default_executable = compile_configured_path(&settings.default_git_path);
    let mut overrides = Vec::new();
    for (repo_raw, git_raw) in &settings.repo_git_paths {
        let repo_trimmed = repo_raw.trim();
        let Some(executable) = compile_configured_path(git_raw) else {
            continue;
        };
        if repo_trimmed.is_empty() {
            continue;
        }
        let expanded_repo = expand_tilde(repo_trimmed);
        let lexical_key = normalize_match_key(&expanded_repo);
        if !lexical_key.is_empty() {
            overrides.push(CompiledOverrideEntry {
                match_key: lexical_key.clone(),
                matched_repo_root: repo_trimmed.to_owned(),
                configured_git_path: git_raw.trim().to_owned(),
                executable: executable.clone(),
            });
        }
        // 在 macOS `/var` -> `/private/var` 等符号链接目录场景下同时登记真实规范化键，
        // 使热路径零 I/O 词法匹配即可命中。
        if let Ok(canonical_repo) = fs::canonicalize(&expanded_repo) {
            let canonical_key = normalize_match_key(&canonical_repo);
            if !canonical_key.is_empty() && canonical_key != lexical_key {
                overrides.push(CompiledOverrideEntry {
                    match_key: canonical_key,
                    matched_repo_root: repo_trimmed.to_owned(),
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

    let mut guard = routing_lock()
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    *guard = CompiledGitRouting {
        default_executable,
        overrides,
    };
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

/// 根据仓库路径选择匹配的 Git 可执行文件并构建隐藏窗口的 [`Command`]。
pub(crate) fn command_for_path(path: Option<&Path>) -> Command {
    let resolved = resolve_from_cache(path);
    match resolved {
        Some(exe) => {
            let mut cmd = crate::platform::background_command(&exe);
            prepend_exe_dir_to_path(&mut cmd, &exe);
            cmd
        }
        None => crate::platform::background_command("git"),
    }
}

/// 查询仓库路径是否命中直接配置或继承父仓库的 Git 覆盖（供设置弹窗展示继承关系）。
pub fn effective_override_for(path: &Path) -> Option<EffectiveGitOverride> {
    let query_key = normalize_match_key(path);
    let canonical_key = fs::canonicalize(path).ok().map(|p| normalize_match_key(&p));
    let guard = routing_lock()
        .read()
        .unwrap_or_else(|poison| poison.into_inner());
    let matched = find_matching_override(&guard.overrides, &query_key).or_else(|| {
        canonical_key
            .as_deref()
            .and_then(|key| find_matching_override(&guard.overrides, key))
    })?;
    let inherited = matched.match_key != query_key
        && canonical_key
            .as_deref()
            .is_none_or(|ck| matched.match_key != ck);
    Some(EffectiveGitOverride {
        matched_repo_root: matched.matched_repo_root.clone(),
        configured_git_path: matched.configured_git_path.clone(),
        inherited,
    })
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
    let resolved = resolve_git_executable(raw)?;
    let is_system_default = resolved.is_none();
    let program = resolved.clone().unwrap_or_else(|| PathBuf::from("git"));

    let mut cmd = crate::platform::background_command(&program);
    if !is_system_default {
        prepend_exe_dir_to_path(&mut cmd, &program);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .arg("--version");

    let output = cmd.output().map_err(|err| {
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

fn prepend_exe_dir_to_path(cmd: &mut Command, exe: &Path) {
    let Some(dir) = exe.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return;
    };
    let existing = std::env::var_os("PATH");
    let mut paths = Vec::new();
    paths.push(dir.to_path_buf());
    if let Some(ref current) = existing {
        for item in std::env::split_paths(current) {
            if item != dir {
                paths.push(item);
            }
        }
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
}

fn locate_system_git() -> Option<PathBuf> {
    let locator = if cfg!(windows) { "where" } else { "which" };
    let output = crate::platform::background_command(locator)
        .arg("git")
        .stdin(Stdio::null())
        .output()
        .ok()?;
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
}
