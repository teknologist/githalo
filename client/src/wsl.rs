//! Windows WSL2 路径解析、双向路径映射与 `wsl.exe` 命令桥接。
//!
//! - 所有路径识别与映射均为纯内存词法操作，零磁盘 I/O、零子进程，对非 WSL 仓库热路径零开销。
//! - 逻辑本身与宿主机操作系统解耦，可在 macOS / Linux / Windows 上运行完整单元测试。

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

const WSLENV_TEMPLATE: &str = "GITHALO_WSLENV_TEMPLATE";

/// Finalize forwarding after callers have set or removed command variables.
/// WSL turns a listed but absent Windows variable into an empty Linux value.
/// Git distinguishes those states for attributes, index files and identities.
pub(crate) fn prepare_command_env(cmd: &mut Command) {
    if !is_wsl_command(cmd) {
        return;
    }
    let template = cmd
        .get_envs()
        .find_map(|(key, value)| (key == WSLENV_TEMPLATE).then_some(value).flatten())
        .or_else(|| {
            cmd.get_envs()
                .find_map(|(key, value)| (key == "WSLENV").then_some(value).flatten())
        })
        .and_then(OsStr::to_str)
        .map(str::to_owned);
    let Some(template) = template else { return };
    let filtered = template
        .split(':')
        .filter(|entry| {
            let name = entry.split('/').next().unwrap_or("");
            if !is_managed_or_conflicting_env(name) {
                return true;
            }
            match cmd
                .get_envs()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
            {
                Some((_, value)) => value.is_some(),
                None => std::env::var_os(name).is_some(),
            }
        })
        .collect::<Vec<_>>()
        .join(":");
    // Keep candidates for reused commands: a later env() can re-enable a key.
    // This private Windows variable is never itself forwarded to Linux.
    cmd.env(WSLENV_TEMPLATE, template).env("WSLENV", filtered);
}

/// All Git process starts must finalize WSL forwarding at the last moment.
pub(crate) trait GitCommandExt {
    fn git_output(&mut self) -> std::io::Result<Output>;
    fn git_spawn(&mut self) -> std::io::Result<Child>;
}

impl GitCommandExt for Command {
    fn git_output(&mut self) -> std::io::Result<Output> {
        prepare_command_env(self);
        self.output()
    }

    fn git_spawn(&mut self) -> std::io::Result<Child> {
        prepare_command_env(self);
        self.spawn()
    }
}

/// WSL2 UNC 主机前缀风格（保留用户或系统规范化后的前缀，避免无谓变更）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WslUncHost {
    /// Windows 11 及新版 WSL 默认：`\\wsl.localhost\<distro>\...`
    WslLocalhost,
    /// Windows 10 及兼容路径：`\\wsl$\<distro>\...`
    WslDollar,
}

impl WslUncHost {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WslLocalhost => "wsl.localhost",
            Self::WslDollar => "wsl$",
        }
    }
}

/// 解析自 Windows WSL2 UNC 路径的结构化目标。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WslPath {
    pub host: WslUncHost,
    pub distro: String,
    /// 对应 WSL 发行版内的 POSIX 绝对路径（始终以 `/` 开头，根目录为 `"/"`）。
    pub linux_path: String,
}

impl WslPath {
    /// 将该 WSL 发行版内的某个 POSIX 绝对路径映射回 Windows UNC 路径（沿用当前 `host` 风格）。
    pub fn to_windows_unc(&self, linux_abs_path: &str) -> PathBuf {
        let normalized = normalize_linux_path(linux_abs_path);
        // Verbatim UNC keeps Win32 from normalizing valid Linux names on the way back.
        let prefix = format!(r"\\?\UNC\{}\{}", self.host.as_str(), self.distro);
        if normalized == "/" {
            PathBuf::from(format!(r"{prefix}\"))
        } else {
            let suffix = normalized.trim_start_matches('/').replace('/', r"\");
            PathBuf::from(format!(r"{prefix}\{suffix}"))
        }
    }
}

/// GitHalo 需要透传至 WSL Linux 侧的固定环境变量白名单（均附带 `/u` 标志：仅 Win32 → WSL 单向传递）。
const BASE_WSLENV_VARS: &[&str] = &[
    "GIT_LITERAL_PATHSPECS",
    "GIT_NO_LAZY_FETCH",
    "GIT_OPTIONAL_LOCKS",
    "GIT_TERMINAL_PROMPT",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "GIT_SSH_COMMAND",
    "LC_ALL",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_ATTR_SOURCE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
    "GIT_CONFIG_COUNT",
    "GITHALO_ORIGINAL_HOOKS",
    "GITHALO_COMMIT_REF",
    "GITHALO_COMMIT_BRANCH",
    "GITHALO_COMMIT_OLD",
    "GITHALO_COMMIT_PARENT",
    "GITHALO_COMMIT_TREE",
    "GITHALO_POST_INDEX",
    "GITHALO_COMMIT_PREPARED",
    "GITHALO_COMMIT_RECEIPT",
    "GITHALO_REF_TRANSACTION",
];

/// 解析路径是否为 Windows WSL2 UNC 路径。
///
/// 兼容全部常见形态（主机名大小写不敏感）：
/// - `\\wsl.localhost\<distro>\...`
/// - `\\wsl$\<distro>\...`
/// - `\\?\UNC\wsl.localhost\<distro>\...`
/// - `\\?\UNC\wsl$\<distro>\...`
/// - `//wsl.localhost/<distro>/...`
/// - `//wsl$/<distro>/...`
pub fn parse_wsl_path(path: &Path) -> Option<WslPath> {
    parse_wsl_path_str(path.to_str()?)
}

/// 从字符串解析 WSL2 UNC 路径。
pub fn parse_wsl_path_str(raw: &str) -> Option<WslPath> {
    let (host, distro, suffix) = wsl_unc_parts(raw)?;
    let mut linux_path = String::new();
    for part in suffix.split(['\\', '/']).filter(|part| !part.is_empty()) {
        linux_path.push('/');
        linux_path.push_str(part);
    }
    if linux_path.is_empty() {
        linux_path.push('/');
    }
    Some(WslPath {
        host,
        distro: distro.to_owned(),
        linux_path,
    })
}

fn wsl_unc_parts(raw: &str) -> Option<(WslUncHost, &str, &str)> {
    let rest = strip_prefix_ignore_ascii_case(raw, r"\\?\UNC\")
        .or_else(|| strip_prefix_ignore_ascii_case(raw, "//?/UNC/"))
        .or_else(|| raw.strip_prefix(r"\\"))
        .or_else(|| raw.strip_prefix("//"))?;

    let (host_raw, rest) = rest.split_once(['\\', '/'])?;
    let host = if host_raw.eq_ignore_ascii_case("wsl.localhost") {
        WslUncHost::WslLocalhost
    } else if host_raw.eq_ignore_ascii_case("wsl$") {
        WslUncHost::WslDollar
    } else {
        return None;
    };

    let (distro, suffix) = rest.split_once(['\\', '/']).unwrap_or((rest, ""));
    if distro.is_empty() || distro == "." || distro == ".." {
        return None;
    }
    Some((host, distro, suffix))
}

pub(crate) fn distro_for_path(path: &Path) -> Option<&str> {
    let (_, distro, _) = wsl_unc_parts(path.to_str()?)?;
    Some(distro)
}

/// 快速判断路径是否位于 WSL2 发行版中。
pub fn is_wsl_path(path: &Path) -> bool {
    distro_for_path(path).is_some()
}

/// 判断原始字符串是否为 WSL 内可直接执行的 Linux 路径（或指向同一发行版的 WSL UNC 路径），
/// 并规范化为发行版内的 POSIX 路径。
///
/// 返回 `Err` 表示明显是 Windows 盘符 / `.exe` 路径或跨发行版路径，不宜直接传给该 WSL 发行版。
pub fn resolve_wsl_git_program(distro: &str, raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    if let Some(wsl) = parse_wsl_path_str(trimmed) {
        if !wsl.distro.eq_ignore_ascii_case(distro) {
            return Err(if crate::i18n::is_zh() {
                format!(
                    "所选 Git 位于另一个 WSL 发行版（{}），与当前仓库所属发行版（{}）不一致",
                    wsl.distro, distro
                )
            } else {
                format!(
                    "Selected Git belongs to a different WSL distribution ({}) than this repository ({})",
                    wsl.distro, distro
                )
            });
        }
        return Ok(Some(wsl.linux_path));
    }

    if trimmed.starts_with('/') {
        return Ok(Some(normalize_linux_path(trimmed)));
    }

    if is_windows_drive_or_exe(trimmed) {
        return Err(if crate::i18n::is_zh() {
            format!(
                "WSL2（{distro}）仓库不能使用 Windows 版 Git，请填写发行版内的 Linux 路径（如 /usr/bin/git）或留空以自动使用默认 git"
            )
        } else {
            format!(
                "WSL2 ({distro}) repositories cannot use a Windows Git binary. Enter a Linux path inside the distribution (e.g. /usr/bin/git) or leave empty to use the default git"
            )
        });
    }

    // 允许用户填写发行版内的命令名或相对路径（例如 `git`、`~/bin/git`）
    Ok(Some(trimmed.to_owned()))
}

/// 将任意路径转换为指定 WSL 发行版内可消费的路径参数：
/// - 同发行版 WSL UNC 路径 → POSIX 绝对路径（`/home/...`）；
/// - Windows 盘符路径（`C:\...` / `\\?\C:\...`）→ `/mnt/c/...`；
/// - 相对路径 → 统一转为 `/` 分隔符；
/// - 已是 POSIX 绝对路径 → 原样返回。
pub fn to_wsl_arg_path(target_distro: &str, path: &Path) -> OsString {
    let Some(raw) = path.to_str() else {
        return path.as_os_str().to_os_string();
    };
    OsString::from(to_wsl_arg_str(target_distro, raw))
}

/// 将字符串路径转换为指定 WSL 发行版内可消费的 POSIX 路径。
pub fn to_wsl_arg_str(target_distro: &str, raw: &str) -> String {
    if let Some(wsl) = parse_wsl_path_str(raw)
        && wsl.distro.eq_ignore_ascii_case(target_distro)
    {
        return wsl.linux_path;
    }

    if let Some(mnt) = windows_drive_to_wsl_mnt(raw) {
        return mnt;
    }

    if raw.starts_with('/') {
        return raw.to_owned();
    }

    raw.replace('\\', "/")
}

/// 将可能为远端 URL 或本地路径的 `location` 转换为适合指定 WSL 发行版 `git` 的参数。
///
/// 远端 URL（`https://`、`ssh://`、`git@host:...` 等）保持原样；
/// Windows UNC / 盘符路径转为 WSL POSIX 路径。
pub fn to_wsl_location(target_distro: &str, value: &str) -> OsString {
    let trimmed = value.trim();
    if trimmed.contains("://") && strip_prefix_ignore_ascii_case(trimmed, "file://").is_none() {
        return OsString::from(value);
    }
    if let Some(wsl) = parse_wsl_path_str(trimmed)
        && wsl.distro.eq_ignore_ascii_case(target_distro)
    {
        return OsString::from(wsl.linux_path);
    }
    if let Some(mnt) = windows_drive_to_wsl_mnt(trimmed) {
        return OsString::from(mnt);
    }
    OsString::from(value)
}

/// 将 WSL 内 `git` 输出的 POSIX 路径转换回 Windows 可通过 `std::fs` 访问的 UNC 路径。
///
/// 若输出本身不是以 `/` 开头的绝对路径（例如相对路径 `.git/hooks`），则原样返回相对 `PathBuf`。
pub fn from_wsl_output_path(context: &WslPath, path: &str) -> PathBuf {
    // The caller has already removed the record delimiter.
    if path.starts_with('/') {
        context.to_windows_unc(path)
    } else {
        PathBuf::from(path.replace('/', r"\"))
    }
}

/// 将 Windows 盘符路径（`C:\foo\bar`、`C:/foo/bar`、`\\?\C:\foo\bar`）转换为 `/mnt/c/foo/bar`。
pub fn windows_drive_to_wsl_mnt(raw: &str) -> Option<String> {
    let stripped = strip_prefix_ignore_ascii_case(raw, r"\\?\")
        .or_else(|| strip_prefix_ignore_ascii_case(raw, "//?/"))
        .unwrap_or(raw);
    let bytes = stripped.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    // 排除 `c:relative` 这种无根目录分隔符的畸形路径，仅匹配 `C:` / `C:\...` / `C:/...`
    if bytes.len() > 2 && bytes[2] != b'\\' && bytes[2] != b'/' {
        return None;
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let rest = stripped[2..].trim_start_matches(['\\', '/']);
    if rest.is_empty() {
        Some(format!("/mnt/{drive}"))
    } else {
        let joined = rest.replace('\\', "/");
        let cleaned = joined.trim_end_matches('/');
        if cleaned.is_empty() {
            Some(format!("/mnt/{drive}"))
        } else {
            Some(format!("/mnt/{drive}/{cleaned}"))
        }
    }
}

/// 构造干净且安全的初始 `WSLENV` 字符串。
///
/// - 保留用户环境里非冲突条目（过滤掉 `GIT_*` / `GITHALO_*` / `PATH` / `LC_ALL` 避免污染隔离）；
/// - 追加 GitHalo 固定白名单（均附带 `/u` 标志，仅从 Win32 单向透传至 WSL）。
pub fn build_base_wslenv(existing: Option<&str>) -> String {
    let mut entries: Vec<String> = Vec::new();
    let mut seen_upper: Vec<String> = Vec::new();

    if let Some(current) = existing {
        for raw_entry in current.split(':').filter(|s| !s.is_empty()) {
            let name = raw_entry.split('/').next().unwrap_or("");
            if name.is_empty() || is_managed_or_conflicting_env(name) {
                continue;
            }
            let key = name.to_ascii_uppercase();
            if !seen_upper.contains(&key) {
                seen_upper.push(key);
                entries.push(raw_entry.to_owned());
            }
        }
    }

    for &var in BASE_WSLENV_VARS {
        let key = var.to_ascii_uppercase();
        if !seen_upper.contains(&key) {
            seen_upper.push(key);
            entries.push(format!("{var}/u"));
        }
    }

    entries.join(":")
}

/// 向已经构造好的 `Command` 安全追加需要透传到 WSL 的动态环境变量名（如 `GIT_CONFIG_KEY_0`）。
///
/// 仅当该命令本身已启用了 `WSLENV`（即确实是 WSL 桥接命令）时生效，对原生本地命令完全零开销。
pub fn append_wslenv(cmd: &mut Command, extra_vars: &[String]) {
    if extra_vars.is_empty() {
        return;
    }
    let existing = cmd
        .get_envs()
        .find_map(|(k, v)| (k == OsStr::new("WSLENV")).then_some(v).flatten())
        .and_then(|v| v.to_str())
        .map(str::to_owned);
    let Some(current) = existing else {
        return;
    };

    let merged = merge_wslenv(&current, extra_vars);
    let template = cmd
        .get_envs()
        .find_map(|(key, value)| (key == WSLENV_TEMPLATE).then_some(value).flatten())
        .and_then(OsStr::to_str)
        .map(|value| merge_wslenv(value, extra_vars));
    if let Some(template) = template {
        cmd.env(WSLENV_TEMPLATE, template);
    }
    cmd.env("WSLENV", merged);
}

/// 合并额外变量名至已有 `WSLENV`（去重，均带 `/u`）。
pub fn merge_wslenv(current: &str, extra_vars: &[String]) -> String {
    let mut entries: Vec<String> = current
        .split(':')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let mut seen_upper: Vec<String> = entries
        .iter()
        .map(|entry| entry.split('/').next().unwrap_or("").to_ascii_uppercase())
        .collect();

    for var in extra_vars {
        let trimmed = var.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_uppercase();
        if !seen_upper.contains(&key) {
            seen_upper.push(key);
            entries.push(format!("{trimmed}/u"));
        }
    }
    entries.join(":")
}

/// 判断命令是否由 `wsl_git_command` 构造（通过是否存在 `WSLENV` 标记判断）。
pub fn is_wsl_command(cmd: &Command) -> bool {
    cmd.get_program().eq_ignore_ascii_case("wsl.exe")
        || cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("WSLENV") && v.is_some())
}

/// 仅用于 WSL 命令：启动器错误可能是 UTF-16，而 Linux Git 输出仍是 UTF-8。
/// 只规范化失败诊断至 stderr，保留 stdout 的二进制 / NUL 分隔数据。
pub(crate) fn normalize_failure_output(output: &mut Output) {
    if output.status.success() {
        return;
    }
    let stderr = decode_diagnostic(&output.stderr);
    let detail = if stderr.trim().is_empty() {
        decode_diagnostic(&output.stdout)
    } else {
        stderr
    };
    output.stderr = detail.into_bytes();
}

fn decode_diagnostic(bytes: &[u8]) -> String {
    let (bytes, big_endian) = if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        (rest, false)
    } else if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        (rest, true)
    } else {
        // 无 BOM 的 wsl.exe 诊断带有 UTF-16LE ASCII 字符的交替 NUL。
        // 普通 Linux UTF-8 错误（包括中文）直接保留。
        let (pairs, remainder) = bytes.as_chunks::<2>();
        let high_zeros = pairs.iter().filter(|pair| pair[1] == 0).count();
        let low_zeros = pairs.iter().filter(|pair| pair[0] == 0).count();
        if !remainder.is_empty() || high_zeros < 2 || high_zeros <= low_zeros {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        (bytes, false)
    };
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            if big_endian {
                u16::from_be_bytes(*pair)
            } else {
                u16::from_le_bytes(*pair)
            }
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// 构建在指定 WSL2 发行版中直接执行 Git 的无窗口后台命令。
///
/// 使用 `wsl.exe -d <distro> --cd / --exec <git_program>`：
/// - `--cd /` 避免 `wsl.exe` 尝试将当前 Windows 工作目录翻译为 `/mnt/...` 带来的额外耗时或警告；
/// - `--exec` 直接跳过 Linux login shell，无二次分词/注入风险，且启动延迟最低。
pub fn wsl_git_command(distro: &str, git_program: Option<&str>) -> Command {
    let existing_wslenv = std::env::var("WSLENV").ok();
    let base_wslenv = build_base_wslenv(existing_wslenv.as_deref());
    let program = git_program
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("git");
    let mut cmd = wsl_exec_command(distro, program);
    cmd.env("WSLENV", base_wslenv);
    cmd
}

fn wsl_exec_command(distro: &str, program: &str) -> Command {
    let mut cmd = crate::platform::background_command("wsl.exe");
    cmd.args(["-d", distro, "--cd", "/", "--exec", program]);
    cmd
}

/// Query Linux only when the Windows share cannot provide a file ID.
#[cfg(windows)]
pub(crate) fn directory_identity(path: &WslPath) -> Result<(u64, u64), String> {
    let error = crate::i18n::tr(
        "无法辨识 WSL Git 目录",
        "Cannot identify the WSL Git directory",
    );
    let output = crate::git::checked(
        wsl_exec_command(&path.distro, "stat")
            .args(["-L", "-c", "%d %i", "--", &path.linux_path])
            .stdin(Stdio::null()),
        error,
    )?;
    parse_directory_identity(&output).ok_or_else(|| error.to_owned())
}

#[cfg(any(windows, test))]
fn parse_directory_identity(output: &[u8]) -> Option<(u64, u64)> {
    let mut fields = std::str::from_utf8(output).ok()?.split_ascii_whitespace();
    let device = fields.next()?.parse().ok()?;
    let inode = fields.next()?.parse().ok()?;
    (inode != 0 && fields.next().is_none()).then_some((device, inode))
}

#[cfg(windows)]
pub(crate) fn worktree_destination(root: &Path, destination: PathBuf) -> Result<PathBuf, String> {
    match (parse_wsl_path(root), parse_wsl_path(&destination)) {
        (None, None) => Ok(destination),
        (Some(source), None) => mounted_path(&source, &destination),
        (Some(source), Some(target)) if source.distro.eq_ignore_ascii_case(&target.distro) => {
            Ok(source.to_windows_unc(&target.linux_path))
        }
        _ => Err(crate::i18n::tr(
            "关联工作树应位于与源仓库相同的 Git 执行环境",
            "The linked worktree must use the same Git environment as its source repository",
        )
        .into()),
    }
}

/// Express a Windows mount in the same distribution used to run Git.
#[cfg(windows)]
fn mounted_path(context: &WslPath, windows_path: &Path) -> Result<PathBuf, String> {
    let error = crate::i18n::tr(
        "无法在 WSL 中访问目标路径",
        "Cannot access the destination path in WSL",
    );
    let output = crate::git::checked(
        wsl_exec_command(&context.distro, "wslpath")
            .args(["-a", "-u"])
            .arg(crate::platform::shell_path(windows_path))
            .stdin(Stdio::null()),
        error,
    )?;
    let path = std::str::from_utf8(output.strip_suffix(b"\n").unwrap_or(&output))
        .ok()
        .filter(|path| path.starts_with('/') && !path.contains('\0'))
        .ok_or_else(|| error.to_owned())?;
    Ok(context.to_windows_unc(path))
}

/// 在 Windows 上针对位于 WSL2 的临时脚本（例如 commit 事务 hooks）批量赋予 Linux 可执行权限 (`0700`)。
///
/// Windows 通过 9P UNC 写入的文件默认不带 POSIX `+x` 位，Linux `git` 会直接忽略无 `+x` 的 hook。
/// 非 WSL 路径直接返回 `Ok(())`。
pub fn chmod_executable_if_wsl(paths: &[PathBuf]) -> Result<(), String> {
    let Some(first) = paths.first() else {
        return Ok(());
    };
    let Some(wsl) = parse_wsl_path(first) else {
        return Ok(());
    };

    let mut linux_paths = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(item) = parse_wsl_path(path) else {
            continue;
        };
        if item.distro.eq_ignore_ascii_case(&wsl.distro) {
            linux_paths.push(item.linux_path);
        }
    }
    if linux_paths.is_empty() {
        return Ok(());
    }

    let mut cmd = wsl_exec_command(&wsl.distro, "chmod");
    cmd.arg("0700").args(&linux_paths).stdin(Stdio::null());
    let mut output = cmd.output().map_err(|err| {
        if crate::i18n::is_zh() {
            format!("无法在 WSL2 中设置脚本执行权限（{err}）")
        } else {
            format!("Could not set script execute permissions in WSL2 ({err})")
        }
    })?;
    normalize_failure_output(&mut output);
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            crate::i18n::tr(
                "无法在 WSL2 中设置脚本执行权限",
                "Could not set script execute permissions in WSL2",
            )
            .into()
        } else if crate::i18n::is_zh() {
            format!("无法在 WSL2 中设置脚本执行权限（{detail}）")
        } else {
            format!("Could not set script execute permissions in WSL2 ({detail})")
        });
    }
    Ok(())
}

/// 在指定 WSL2 发行版中定位某个 Git 可执行文件的完整 Linux 路径（通过 `which`）。
pub fn locate_wsl_git(distro: &str, program: &str) -> Option<String> {
    if program.starts_with('/') {
        return Some(normalize_linux_path(program));
    }
    let output = wsl_exec_command(distro, "which")
        .arg(program)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// 为 Windows 上的 WSL2 仓库构造交互式终端启动命令（直接打开对应发行版 Shell 并定位到目录）。
#[cfg(windows)]
pub fn wsl_terminal_command(wsl: &WslPath) -> Command {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;

    let mut cmd = Command::new("wsl.exe");
    cmd.creation_flags(CREATE_NEW_CONSOLE)
        .args(["-d", &wsl.distro, "--cd", &wsl.linux_path]);
    cmd
}

fn normalize_linux_path(raw: &str) -> String {
    let mut out = String::new();
    for seg in raw.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.push_str(seg);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn strip_prefix_ignore_ascii_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() < prefix.len() || !value.is_char_boundary(prefix.len()) {
        return None;
    }
    value[..prefix.len()]
        .eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

fn is_windows_drive_or_exe(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let has_exe = bytes
        .last_chunk::<4>()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(b".exe"));
    let has_backslash = raw.contains('\\');
    has_drive || has_exe || has_backslash
}

fn is_managed_or_conflicting_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "PATH"
        || upper == "LC_ALL"
        || upper == "WSLENV"
        || upper.starts_with("GIT_")
        || upper.starts_with("GITHALO_")
        || upper.starts_with("SSH_ASKPASS")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output_with_status(success: bool, stdout: Vec<u8>, stderr: Vec<u8>) -> Output {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        Output {
            status: std::process::ExitStatus::from_raw(if success { 0 } else { 256 }),
            stdout,
            stderr,
        }
    }

    #[test]
    fn decodes_wsl_launcher_diagnostics_with_and_without_bom() {
        let message = "未安装适用于 Linux 的 Windows 子系统。请运行 wsl.exe --install。\r\n";
        let utf16: Vec<u8> = message.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut with_bom = vec![0xff, 0xfe];
        with_bom.extend_from_slice(&utf16);
        let mut big_endian = vec![0xfe, 0xff];
        big_endian.extend(message.encode_utf16().flat_map(u16::to_be_bytes));
        for encoded in [utf16, with_bom, big_endian] {
            for on_stdout in [false, true] {
                let mut output = if on_stdout {
                    output_with_status(false, encoded.clone(), Vec::new())
                } else {
                    output_with_status(false, Vec::new(), encoded.clone())
                };
                let original_stdout = output.stdout.clone();
                normalize_failure_output(&mut output);
                assert_eq!(String::from_utf8(output.stderr).unwrap(), message);
                assert_eq!(output.stdout, original_stdout);
            }
        }
    }

    #[test]
    fn preserves_linux_utf8_diagnostics_and_prefers_stderr() {
        for message in [
            "fatal: not a git repository\n",
            "fatal: 无法读取仓库 🦀\n",
            "",
        ] {
            let mut output = output_with_status(false, Vec::new(), message.as_bytes().to_vec());
            normalize_failure_output(&mut output);
            assert_eq!(output.stderr, message.as_bytes());
        }
        let mut output =
            output_with_status(false, b"other output".to_vec(), b"fatal: error".to_vec());
        normalize_failure_output(&mut output);
        assert_eq!(output.stderr, b"fatal: error");
        let mut output = output_with_status(false, b"fatal: fallback".to_vec(), b" \r\n".to_vec());
        normalize_failure_output(&mut output);
        assert_eq!(output.stderr, b"fatal: fallback");
    }

    #[test]
    fn leaves_successful_git_output_byte_for_byte_unchanged() {
        let stdout = b"a\0b\0\xff\xfe\x80".to_vec();
        let stderr: Vec<u8> = "warning: WSL\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut output = output_with_status(true, stdout.clone(), stderr.clone());
        normalize_failure_output(&mut output);
        assert_eq!(output.stdout, stdout);
        assert_eq!(output.stderr, stderr);
    }

    #[test]
    fn parses_all_wsl_unc_variants_and_preserves_host_style() {
        let cases = [
            (
                r"\\wsl.localhost\Ubuntu\home\alice\repo",
                WslUncHost::WslLocalhost,
                "Ubuntu",
                "/home/alice/repo",
            ),
            (
                r"\\WSL.LOCALHOST\Ubuntu-24.04\workspace\my app",
                WslUncHost::WslLocalhost,
                "Ubuntu-24.04",
                "/workspace/my app",
            ),
            (
                r"\\?\UNC\wsl.localhost\Debian\srv\git\demo",
                WslUncHost::WslLocalhost,
                "Debian",
                "/srv/git/demo",
            ),
            (
                r"\\wsl$\Ubuntu\home\bob\code",
                WslUncHost::WslDollar,
                "Ubuntu",
                "/home/bob/code",
            ),
            (r"\\?\UNC\wsl$\Arch\", WslUncHost::WslDollar, "Arch", "/"),
            (
                "//wsl.localhost/Ubuntu/home/alice/repo/",
                WslUncHost::WslLocalhost,
                "Ubuntu",
                "/home/alice/repo",
            ),
        ];

        for (input, host, distro, linux) in cases {
            let parsed = parse_wsl_path_str(input).expect(input);
            assert_eq!(parsed.host, host, "host mismatch for {input}");
            assert_eq!(parsed.distro, distro, "distro mismatch for {input}");
            assert_eq!(parsed.linux_path, linux, "linux_path mismatch for {input}");
        }

        // 非 WSL 路径应返回 None
        for non_wsl in [
            r"C:\Users\alice\repo",
            r"\\?\D:\code\repo",
            r"\\fileserver\share\repo",
            r"\\wsl.localhost",
            r"\\wsl.localhost\",
            "/Users/alice/repo",
            "src/main.rs",
        ] {
            assert!(
                parse_wsl_path_str(non_wsl).is_none(),
                "should not parse as WSL: {non_wsl}"
            );
        }
    }

    #[test]
    fn round_trips_wsl_output_paths_and_windows_drive_mounts() {
        let ctx_localhost = parse_wsl_path_str(r"\\wsl.localhost\Ubuntu\home\alice\repo").unwrap();
        assert_eq!(
            from_wsl_output_path(&ctx_localhost, "/home/alice/repo/.git"),
            PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo\.git")
        );
        assert_eq!(
            from_wsl_output_path(&ctx_localhost, "/"),
            PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\")
        );
        assert_eq!(
            from_wsl_output_path(&ctx_localhost, ".git/hooks"),
            PathBuf::from(r".git\hooks")
        );

        let ctx_dollar = parse_wsl_path_str(r"\\wsl$\Debian\work\app").unwrap();
        assert_eq!(
            from_wsl_output_path(&ctx_dollar, "/work/app-wt"),
            PathBuf::from(r"\\?\UNC\wsl$\Debian\work\app-wt")
        );

        assert_eq!(
            to_wsl_arg_str("Ubuntu", r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo"),
            "/home/alice/repo"
        );
        assert_eq!(
            to_wsl_arg_str("Ubuntu", r"C:\Users\Alice\Temp\patch.diff"),
            "/mnt/c/Users/Alice/Temp/patch.diff"
        );
        assert_eq!(
            to_wsl_arg_str("Ubuntu", r"\\?\D:\repos\demo\"),
            "/mnt/d/repos/demo"
        );
        assert_eq!(
            to_wsl_arg_str("Ubuntu", r"src\ui\admin.rs"),
            "src/ui/admin.rs"
        );
    }

    #[test]
    fn round_trips_whitespace_in_repository_names() {
        let original = Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\ demo ");
        let context = parse_wsl_path(original).unwrap();
        assert_eq!(context.linux_path, "/home/alice/ demo ");
        assert_eq!(to_wsl_arg_path("Ubuntu", original), "/home/alice/ demo ");
        assert_eq!(
            from_wsl_output_path(&context, &context.linux_path),
            original
        );
        assert_eq!(
            from_wsl_output_path(&context, "/home/alice/demo\n"),
            PathBuf::from("\\\\?\\UNC\\wsl.localhost\\Ubuntu\\home\\alice\\demo\n")
        );
    }

    #[test]
    fn directory_identity_requires_an_inode_from_stat() {
        assert_eq!(
            parse_directory_identity(b"2049 660233\n"),
            Some((2049, 660233))
        );
        assert_eq!(parse_directory_identity(b"0 660234\n"), Some((0, 660234)));
        for invalid in [b"2049 0\n".as_slice(), b"2049", b"2049 -1", b"2049 1 2"] {
            assert_eq!(parse_directory_identity(invalid), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn linked_worktree_keeps_the_source_distribution_and_share_alias() {
        let source = Path::new(r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\repo");
        assert_eq!(
            worktree_destination(source, PathBuf::from(r"\\wsl$\Ubuntu\home\alice\linked "))
                .unwrap(),
            PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\home\alice\linked ")
        );
        assert!(
            worktree_destination(source, PathBuf::from(r"\\wsl$\Debian\home\alice\linked"))
                .is_err()
        );
        assert!(
            worktree_destination(
                Path::new(r"C:\repo"),
                PathBuf::from(r"\\wsl$\Ubuntu\home\alice\linked"),
            )
            .is_err()
        );
    }

    #[test]
    fn to_wsl_location_keeps_remote_urls_and_converts_local_paths() {
        assert_eq!(
            to_wsl_location("Ubuntu", "https://github.com/chobitsX/githalo.git"),
            OsString::from("https://github.com/chobitsX/githalo.git")
        );
        assert_eq!(
            to_wsl_location("Ubuntu", "git@github.com:chobitsX/githalo.git"),
            OsString::from("git@github.com:chobitsX/githalo.git")
        );
        assert_eq!(
            to_wsl_location("Ubuntu", r"\\wsl.localhost\Ubuntu\srv\origin.git"),
            OsString::from("/srv/origin.git")
        );
        assert_eq!(
            to_wsl_location("Ubuntu", r"D:\bare\origin.git"),
            OsString::from("/mnt/d/bare/origin.git")
        );
    }

    #[test]
    fn resolve_wsl_git_program_validates_linux_and_rejects_windows_binaries() {
        assert_eq!(resolve_wsl_git_program("Ubuntu", "").unwrap(), None);
        assert_eq!(
            resolve_wsl_git_program("Ubuntu", "/usr/local/bin/git").unwrap(),
            Some("/usr/local/bin/git".to_owned())
        );
        assert_eq!(
            resolve_wsl_git_program("Ubuntu", r"\\wsl.localhost\Ubuntu\usr\bin\git").unwrap(),
            Some("/usr/bin/git".to_owned())
        );
        assert!(resolve_wsl_git_program("Ubuntu", r"C:\Program Files\Git\cmd\git.exe").is_err());
        assert!(resolve_wsl_git_program("Ubuntu", r"\\wsl.localhost\Debian\usr\bin\git").is_err());
        assert_eq!(
            resolve_wsl_git_program("Ubuntu", "自定义")
                .unwrap()
                .as_deref(),
            Some("自定义")
        );
        assert!(resolve_wsl_git_program("Ubuntu", "自定义.ExE").is_err());
    }

    #[test]
    fn resolve_wsl_git_program_handles_unicode_without_panicking() {
        for name in ["工具", "工具git", "é", "🦀git", "git工具"] {
            for input in [name.to_owned(), format!("~/bin/{name}")] {
                assert_eq!(
                    resolve_wsl_git_program("Ubuntu", &input).unwrap(),
                    Some(input)
                );
            }
            for input in [format!(r"C:\{name}"), format!("{name}.ExE")] {
                assert!(resolve_wsl_git_program("Ubuntu", &input).is_err());
            }
        }
    }

    #[test]
    fn build_and_merge_wslenv_filters_conflicting_git_vars_and_appends_dynamic_keys() {
        let base = build_base_wslenv(Some("USERPROFILE/p:GIT_DIR/p:PATH/l:MY_CUSTOM_FLAG:LC_ALL"));
        let parts: Vec<&str> = base.split(':').collect();
        assert!(parts.contains(&"USERPROFILE/p"));
        assert!(parts.contains(&"MY_CUSTOM_FLAG"));
        assert!(!parts.iter().any(|p| p.starts_with("GIT_DIR")));
        assert!(!parts.iter().any(|p| p.starts_with("PATH")));
        assert!(parts.contains(&"GIT_TERMINAL_PROMPT/u"));
        assert!(parts.contains(&"GIT_INDEX_FILE/u"));
        assert!(parts.contains(&"GITHALO_COMMIT_RECEIPT/u"));

        let merged = merge_wslenv(
            &base,
            &[
                "GIT_CONFIG_KEY_0".to_owned(),
                "GIT_CONFIG_VALUE_0".to_owned(),
                "GIT_TERMINAL_PROMPT".to_owned(),
            ],
        );
        assert!(merged.split(':').any(|p| p == "GIT_CONFIG_KEY_0/u"));
        assert!(merged.split(':').any(|p| p == "GIT_CONFIG_VALUE_0/u"));
        // 去重：GIT_TERMINAL_PROMPT/u 只应出现一次
        assert_eq!(
            merged
                .split(':')
                .filter(|p| p.starts_with("GIT_TERMINAL_PROMPT"))
                .count(),
            1
        );
    }

    #[test]
    fn wsl_git_command_uses_exec_without_shell_and_supports_dynamic_wslenv() {
        let mut cmd = wsl_git_command("Ubuntu", Some("/usr/bin/git"));
        assert!(is_wsl_command(&cmd));
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec!["-d", "Ubuntu", "--cd", "/", "--exec", "/usr/bin/git"]
        );

        append_wslenv(&mut cmd, &["GIT_CONFIG_KEY_0".to_owned()]);
        let wslenv = cmd
            .get_envs()
            .find_map(|(k, v)| (k == OsStr::new("WSLENV")).then_some(v).flatten())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(wslenv.split(':').any(|p| p == "GIT_CONFIG_KEY_0/u"));
    }

    #[test]
    fn wsl_forwarding_omits_removed_variables_but_keeps_intentional_empty_values() {
        let mut cmd = wsl_git_command("Ubuntu", None);
        for variable in BASE_WSLENV_VARS {
            cmd.env_remove(variable);
        }
        cmd.env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_ASKPASS", "")
            .env("GIT_AUTHOR_NAME", "中文作者");
        prepare_command_env(&mut cmd);
        let forwarded = cmd
            .get_envs()
            .find_map(|(k, v)| (k == "WSLENV").then_some(v).flatten())
            .unwrap();
        let entries: Vec<_> = forwarded.to_str().unwrap().split(':').collect();
        for absent in [
            "GIT_ATTR_SOURCE/u",
            "GIT_INDEX_FILE/u",
            "GIT_GRAFT_FILE/u",
            "GIT_AUTHOR_EMAIL/u",
            "GIT_CONFIG_COUNT/u",
        ] {
            assert!(!entries.contains(&absent), "{absent}: {entries:?}");
        }
        for present in [
            "GIT_LITERAL_PATHSPECS/u",
            "GIT_ASKPASS/u",
            "GIT_AUTHOR_NAME/u",
        ] {
            assert!(entries.contains(&present), "{present}: {entries:?}");
        }
    }

    #[test]
    fn reused_wsl_commands_forward_late_values_and_dynamic_auth_settings() {
        let mut cmd = wsl_git_command("Ubuntu", None);
        cmd.env_remove("GIT_INDEX_FILE");
        prepare_command_env(&mut cmd);
        cmd.env("GIT_INDEX_FILE", "/home/用户/repo/.git/test-index");
        append_wslenv(
            &mut cmd,
            &["GIT_CONFIG_KEY_0".into(), "GIT_CONFIG_VALUE_0".into()],
        );
        cmd.env("GIT_CONFIG_KEY_0", "core.autocrlf")
            .env("GIT_CONFIG_VALUE_0", "false");
        prepare_command_env(&mut cmd);
        let forwarded = cmd
            .get_envs()
            .find_map(|(k, v)| (k == "WSLENV").then_some(v).flatten())
            .unwrap()
            .to_str()
            .unwrap();
        for key in [
            "GIT_INDEX_FILE/u",
            "GIT_CONFIG_KEY_0/u",
            "GIT_CONFIG_VALUE_0/u",
        ] {
            assert!(
                forwarded.split(':').any(|entry| entry == key),
                "{key}: {forwarded}"
            );
        }
        assert!(!forwarded.contains(WSLENV_TEMPLATE));
    }

    #[test]
    fn native_commands_keep_their_environment_untouched() {
        let mut cmd = Command::new("git");
        cmd.env_remove("GIT_ATTR_SOURCE").env("GIT_ASKPASS", "");
        let before: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(OsStr::to_owned)))
            .collect();
        prepare_command_env(&mut cmd);
        let after: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(OsStr::to_owned)))
            .collect();
        assert_eq!(before, after);
    }
}
