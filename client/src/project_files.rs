use crate::wsl::GitCommandExt as _;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    process::Stdio,
};

use crate::git::{os_string, read_command};
use crate::i18n::{is_zh, tr};

pub const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileGitStatus {
    Modified,
    Added,
    Untracked,
    Conflicted,
}

impl FileGitStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Untracked => "U",
            Self::Conflicted => "!",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectFileContent {
    Directory,
    Text {
        content: String,
        total_bytes: u64,
        truncated: bool,
    },
    Binary {
        total_bytes: u64,
    },
}

fn validate_relative(relative: &Path, allow_empty: bool) -> Result<(), String> {
    let mut components = relative.components().peekable();
    if components.peek().is_none() {
        return if allow_empty {
            Ok(())
        } else {
            Err(tr("文件路径不能为空", "The file path cannot be empty").into())
        };
    }
    for (idx, component) in components.enumerate() {
        let Component::Normal(part) = component else {
            return Err(tr(
                "路径必须位于当前仓库工作树内",
                "The path must be inside the current worktree",
            )
            .into());
        };
        if idx == 0 && is_git_dir_name(part) {
            return Err(tr(
                "不允许直接操作 .git 内部目录",
                "Changing the .git directory directly is not allowed",
            )
            .into());
        }
    }
    Ok(())
}

fn is_git_dir_name(name: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    return name.eq_ignore_ascii_case(".git");
    #[cfg(not(windows))]
    return name == ".git";
}

fn canonical_root(root: &Path) -> Result<PathBuf, String> {
    if cfg!(windows) && crate::wsl::is_wsl_path(root) {
        crate::git::verify_root(root)?;
    }
    root.canonicalize().map_err(|e| {
        if is_zh() {
            format!("无法访问仓库根目录 {}（{e}）", root.display())
        } else {
            format!(
                "Could not access the repository root {} ({e})",
                root.display()
            )
        }
    })
}

fn resolve_existing(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative(relative, false)?;
    let root_real = canonical_root(root)?;
    let full = root_real.join(relative);
    let real = full.canonicalize().map_err(|e| {
        if is_zh() {
            format!("无法访问 {}（{e}）", relative.display())
        } else {
            format!("Could not access {} ({e})", relative.display())
        }
    })?;
    if !real.starts_with(&root_real) {
        return Err(tr(
            "目标路径超出了仓库工作树范围",
            "The target path is outside the worktree",
        )
        .into());
    }
    Ok(real)
}

fn resolve_new_target(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative(relative, false)?;
    let root_real = canonical_root(root)?;
    let full = root_real.join(relative);
    // Reject writing through an existing or dangling symlink at the target path itself or any
    // ancestor that escapes `root_real`.
    let mut cur = root_real.clone();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(tr(
                "路径必须位于当前仓库工作树内",
                "The path must be inside the current worktree",
            )
            .into());
        };
        cur.push(part);
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                let resolved = cur.canonicalize().map_err(|_| {
                    tr(
                        "不允许通过悬空符号链接写入文件",
                        "Writing through a dangling symbolic link is not allowed",
                    )
                    .to_owned()
                })?;
                if !resolved.starts_with(&root_real) {
                    return Err(tr(
                        "目标路径通过符号链接超出了仓库工作树范围",
                        "The target path leaves the worktree through a symbolic link",
                    )
                    .into());
                }
            }
        } else {
            break;
        }
    }
    let mut probe = full.as_path();
    while !probe.exists() {
        probe = probe.parent().ok_or_else(|| {
            tr("目标父目录无效", "The target parent folder is invalid").to_owned()
        })?;
    }
    let ancestor_real = probe.canonicalize().map_err(|e| {
        if is_zh() {
            format!("无法访问目录 {}（{e}）", probe.display())
        } else {
            format!("Could not access folder {} ({e})", probe.display())
        }
    })?;
    if !ancestor_real.starts_with(&root_real) {
        return Err(tr(
            "目标路径超出了仓库工作树范围",
            "The target path is outside the worktree",
        )
        .into());
    }
    Ok(full)
}

/// Resolves an existing entry without following a symlink on the final path component, so
/// deleting or renaming a symlink acts on the link itself rather than destroying its target.
fn resolve_existing_nofollow_leaf(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative(relative, false)?;
    let root_real = canonical_root(root)?;
    let file_name = relative
        .file_name()
        .ok_or_else(|| tr("文件路径无效", "The file path is invalid").to_owned())?;
    let parent_rel = relative.parent().unwrap_or_else(|| Path::new(""));
    let parent_real = if parent_rel.as_os_str().is_empty() {
        root_real.clone()
    } else {
        root_real.join(parent_rel).canonicalize().map_err(|e| {
            if is_zh() {
                format!("无法访问目录 {}（{e}）", parent_rel.display())
            } else {
                format!("Could not access folder {} ({e})", parent_rel.display())
            }
        })?
    };
    if !parent_real.starts_with(&root_real) {
        return Err(tr(
            "目标路径超出了仓库工作树范围",
            "The target path is outside the worktree",
        )
        .into());
    }
    let candidate = parent_real.join(file_name);
    fs::symlink_metadata(&candidate).map_err(|e| {
        if is_zh() {
            format!("无法访问 {}（{e}）", relative.display())
        } else {
            format!("Could not access {} ({e})", relative.display())
        }
    })?;
    Ok(candidate)
}

pub fn children(root: &Path, relative: &Path) -> Result<Vec<ProjectEntry>, String> {
    validate_relative(relative, true)?;
    if cfg!(windows) && crate::wsl::is_wsl_path(root) {
        crate::git::verify_root(root)?;
    }
    let dir = root.join(relative);
    let real = dir.canonicalize().map_err(|e| {
        if is_zh() {
            format!("无法访问 {}（{e}）", dir.display())
        } else {
            format!("Could not access {} ({e})", dir.display())
        }
    })?;
    if real != dir || !real.starts_with(root) {
        return Err(tr(
            "目录位置已变化，请重新读取工作树",
            "The folder changed. Reload the worktree and try again",
        )
        .into());
    }
    let listing = fs::read_dir(&real).map_err(|e| {
        if is_zh() {
            format!("无法读取 {}（{e}）", real.display())
        } else {
            format!("Could not read {} ({e})", real.display())
        }
    })?;
    let depth = relative.components().count();
    let mut entries = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if is_git_dir_name(&name) {
            continue;
        }
        let ty = match entry.file_type() {
            Ok(ty) => ty,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        };
        entries.push(ProjectEntry {
            path: relative.join(&name),
            name: name.to_string_lossy().into_owned(),
            is_dir: crate::platform::can_descend(&entry, ty),
            depth,
            expanded: false,
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.path.cmp(&b.path)));
    Ok(entries)
}

pub fn read_file(root: &Path, relative: &Path) -> Result<ProjectFileContent, String> {
    let real = resolve_existing(root, relative)?;
    let meta = fs::metadata(&real).map_err(|e| {
        if is_zh() {
            format!("无法读取文件信息 {}（{e}）", relative.display())
        } else {
            format!("Could not read file info for {} ({e})", relative.display())
        }
    })?;
    if meta.is_dir() {
        return Ok(ProjectFileContent::Directory);
    }
    let total_bytes = meta.len();
    let mut file = fs::File::open(&real).map_err(|e| {
        if is_zh() {
            format!("无法打开 {}（{e}）", relative.display())
        } else {
            format!("Could not open {} ({e})", relative.display())
        }
    })?;
    let mut buf = Vec::new();
    let read_cap = (MAX_PREVIEW_BYTES as u64).saturating_add(1);
    file.by_ref()
        .take(read_cap)
        .read_to_end(&mut buf)
        .map_err(|e| {
            if is_zh() {
                format!("无法读取 {}（{e}）", relative.display())
            } else {
                format!("Could not read {} ({e})", relative.display())
            }
        })?;
    let truncated = buf.len() > MAX_PREVIEW_BYTES;
    if truncated {
        buf.truncate(MAX_PREVIEW_BYTES);
    }
    let probe_len = buf.len().min(8192);
    if buf[..probe_len].contains(&0) {
        return Ok(ProjectFileContent::Binary { total_bytes });
    }
    let content = String::from_utf8_lossy(&buf).into_owned();
    Ok(ProjectFileContent::Text {
        content,
        total_bytes,
        truncated,
    })
}

pub fn write_file(root: &Path, relative: &Path, content: &str) -> Result<(), String> {
    let full = resolve_new_target(root, relative)?;
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            if is_zh() {
                format!("无法创建目录 {}（{e}）", parent.display())
            } else {
                format!("Could not create folder {} ({e})", parent.display())
            }
        })?;
    }
    fs::write(&full, content.as_bytes()).map_err(|e| {
        if is_zh() {
            format!("无法保存文件 {}（{e}）", relative.display())
        } else {
            format!("Could not save file {} ({e})", relative.display())
        }
    })
}

pub fn create_file(root: &Path, relative: &Path) -> Result<(), String> {
    let full = resolve_new_target(root, relative)?;
    if full.exists() {
        return Err(if is_zh() {
            format!("文件 {} 已存在", relative.display())
        } else {
            format!("File {} already exists", relative.display())
        });
    }
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            if is_zh() {
                format!("无法创建父目录 {}（{e}）", parent.display())
            } else {
                format!("Could not create parent folder {} ({e})", parent.display())
            }
        })?;
    }
    fs::write(&full, b"").map_err(|e| {
        if is_zh() {
            format!("无法新建文件 {}（{e}）", relative.display())
        } else {
            format!("Could not create file {} ({e})", relative.display())
        }
    })
}

pub fn create_dir(root: &Path, relative: &Path) -> Result<(), String> {
    let full = resolve_new_target(root, relative)?;
    if full.exists() {
        return Err(if is_zh() {
            format!("路径 {} 已存在", relative.display())
        } else {
            format!("Path {} already exists", relative.display())
        });
    }
    fs::create_dir_all(&full).map_err(|e| {
        if is_zh() {
            format!("无法新建文件夹 {}（{e}）", relative.display())
        } else {
            format!("Could not create folder {} ({e})", relative.display())
        }
    })
}

pub fn rename_entry(root: &Path, from: &Path, to: &Path) -> Result<(), String> {
    let src = resolve_existing_nofollow_leaf(root, from)?;
    let dst = resolve_new_target(root, to)?;
    if src == dst {
        return Err(tr(
            "新名称与原名称相同",
            "The new name is the same as the old name",
        )
        .into());
    }
    if fs::symlink_metadata(&dst).is_ok() {
        return Err(if is_zh() {
            format!("目标路径 {} 已存在", to.display())
        } else {
            format!("Target path {} already exists", to.display())
        });
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            if is_zh() {
                format!("无法创建目标父目录 {}（{e}）", parent.display())
            } else {
                format!(
                    "Could not create target parent folder {} ({e})",
                    parent.display()
                )
            }
        })?;
    }
    fs::rename(&src, &dst).map_err(|e| {
        if is_zh() {
            format!("无法将 {} 重命名为 {}（{e}）", from.display(), to.display())
        } else {
            format!(
                "Could not rename {} to {} ({e})",
                from.display(),
                to.display()
            )
        }
    })
}

pub fn delete_entry(root: &Path, relative: &Path) -> Result<(), String> {
    let full = resolve_existing_nofollow_leaf(root, relative)?;
    let meta = fs::symlink_metadata(&full).map_err(|e| {
        if is_zh() {
            format!("无法读取 {}（{e}）", relative.display())
        } else {
            format!("Could not read {} ({e})", relative.display())
        }
    })?;
    #[cfg(windows)]
    if crate::platform::is_directory_link(&meta) {
        return fs::remove_dir(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除目录链接 {}（{e}）", relative.display())
            } else {
                format!("Could not delete folder link {} ({e})", relative.display())
            }
        });
    }
    if meta.file_type().is_symlink() {
        fs::remove_file(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除符号链接 {}（{e}）", relative.display())
            } else {
                format!(
                    "Could not delete symbolic link {} ({e})",
                    relative.display()
                )
            }
        })
    } else if meta.is_dir() {
        fs::remove_dir_all(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除文件夹 {}（{e}）", relative.display())
            } else {
                format!("Could not delete folder {} ({e})", relative.display())
            }
        })
    } else {
        fs::remove_file(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除文件 {}（{e}）", relative.display())
            } else {
                format!("Could not delete file {} ({e})", relative.display())
            }
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GutterDiffKind {
    Added,
    Modified,
    DeletedAbove,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GutterDiffHunk {
    /// 0-based start line index in the current working file.
    pub new_start: usize,
    /// Number of lines in the current working file covered by this hunk (`0` for pure deletion).
    pub new_count: usize,
    /// 1-based start line in `HEAD`.
    pub old_start: usize,
    pub kind: GutterDiffKind,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GutterDiffMap {
    /// 0-based line index -> gutter marker kind.
    pub line_kinds: BTreeMap<usize, GutterDiffKind>,
    pub hunks: Vec<GutterDiffHunk>,
}

impl GutterDiffMap {
    pub fn hunk_for_line(&self, line_idx: usize) -> Option<&GutterDiffHunk> {
        self.hunks
            .iter()
            .find(|h| {
                if h.new_count == 0 {
                    h.new_start == line_idx
                } else {
                    line_idx >= h.new_start && line_idx < h.new_start + h.new_count
                }
            })
            .or_else(|| {
                // Pure deletion right at EOF (`new_start == line_count`) attaches to the final line.
                self.hunks
                    .iter()
                    .find(|h| h.new_count == 0 && h.new_start == line_idx.saturating_add(1))
            })
    }
}

/// Compute per-line Git diff markers for `relative` against `HEAD`.
pub fn line_diff_markers(root: &Path, relative: &Path) -> Result<GutterDiffMap, String> {
    const MAX_GUTTER_DIFF_BYTES: usize = 512 * 1024;
    validate_relative(relative, false)?;

    // Skip binary or oversized files up front so `git diff -U0` cannot blow up memory.
    if let Ok(real) = resolve_existing(root, relative)
        && let Ok(meta) = fs::metadata(&real)
    {
        if meta.len() > MAX_PREVIEW_BYTES as u64 {
            return Ok(GutterDiffMap::default());
        }
        if let Ok(mut f) = fs::File::open(&real) {
            let mut probe = [0u8; 8192];
            if let Ok(n) = f.read(&mut probe)
                && probe[..n].contains(&0)
            {
                return Ok(GutterDiffMap::default());
            }
        }
    }

    // Check if the file is tracked in HEAD using exact path bytes (no UTF-8 lossy conversion).
    let pathspec = crate::platform::git_path(relative);
    let mut head_spec = OsString::from("HEAD:");
    head_spec.push(&pathspec);
    let in_head = read_command(root)
        .args(["cat-file", "-e"])
        .arg(&head_spec)
        .git_output()
        .is_ok_and(|out| out.status.success());

    if !in_head {
        let mut map = GutterDiffMap::default();
        if let Ok(ProjectFileContent::Text {
            content,
            truncated: false,
            ..
        }) = read_file(root, relative)
        {
            let lines: Vec<String> = content.lines().map(ToOwned::to_owned).collect();
            let count = lines.len();
            if count > 0 {
                for idx in 0..count {
                    map.line_kinds.insert(idx, GutterDiffKind::Added);
                }
                map.hunks.push(GutterDiffHunk {
                    new_start: 0,
                    new_count: count,
                    old_start: 0,
                    kind: GutterDiffKind::Added,
                    old_lines: Vec::new(),
                    new_lines: lines,
                });
            }
        }
        return Ok(map);
    }

    let mut child = read_command(root)
        .args([
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-U0",
            "HEAD",
            "--",
        ])
        .arg(pathspec)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .git_spawn()
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    let cap = (MAX_GUTTER_DIFF_BYTES as u64).saturating_add(1);
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout.take(cap).read_to_end(&mut buf);
    }
    if buf.len() > MAX_GUTTER_DIFF_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return Ok(GutterDiffMap::default());
    }
    let Ok(status) = child.wait() else {
        return Ok(GutterDiffMap::default());
    };
    if !status.success() {
        return Ok(GutterDiffMap::default());
    }
    let patch = String::from_utf8_lossy(&buf);
    Ok(parse_unified_zero_hunks(&patch))
}

fn parse_unified_zero_hunks(patch: &str) -> GutterDiffMap {
    let mut map = GutterDiffMap::default();
    let mut current: Option<GutterDiffHunk> = None;

    let flush = |cur: &mut Option<GutterDiffHunk>, map: &mut GutterDiffMap| {
        if let Some(hunk) = cur.take() {
            if hunk.new_count == 0 {
                map.line_kinds
                    .entry(hunk.new_start)
                    .or_insert(GutterDiffKind::DeletedAbove);
            } else {
                for idx in hunk.new_start..hunk.new_start + hunk.new_count {
                    map.line_kinds.insert(idx, hunk.kind);
                }
            }
            map.hunks.push(hunk);
        }
    };

    for line in patch.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            flush(&mut current, &mut map);
            if let Some((old_start, old_count, new_start_1, new_count)) = parse_hunk_header(header)
            {
                let kind = if old_count == 0 {
                    GutterDiffKind::Added
                } else if new_count == 0 {
                    GutterDiffKind::DeletedAbove
                } else {
                    GutterDiffKind::Modified
                };
                let new_start = if new_count == 0 {
                    new_start_1
                } else {
                    new_start_1.saturating_sub(1)
                };
                current = Some(GutterDiffHunk {
                    new_start,
                    new_count,
                    old_start,
                    kind,
                    old_lines: Vec::new(),
                    new_lines: Vec::new(),
                });
            }
        } else if let Some(hunk) = current.as_mut() {
            if let Some(removed) = line.strip_prefix('-') {
                hunk.old_lines.push(removed.to_owned());
            } else if let Some(added) = line.strip_prefix('+') {
                hunk.new_lines.push(added.to_owned());
            }
        }
    }
    flush(&mut current, &mut map);
    map
}

fn parse_hunk_header(after_at: &str) -> Option<(usize, usize, usize, usize)> {
    let range_part = after_at.split(" @@").next()?;
    let mut parts = range_part.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    let parse_pair = |raw: &str| -> Option<(usize, usize)> {
        if let Some((a, b)) = raw.split_once(',') {
            Some((a.parse().ok()?, b.parse().ok()?))
        } else {
            Some((raw.parse().ok()?, 1))
        }
    };
    let (old_start, old_count) = parse_pair(old_part)?;
    let (new_start, new_count) = parse_pair(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

/// Apply a single-hunk rollback directly to in-memory text, preserving line endings and all other
/// edits so the rollback is undoable inside the editor.
pub fn rollback_hunk_in_text(text: &str, hunk: &GutterDiffHunk) -> String {
    let uses_crlf = text.contains("\r\n");
    let eol = if uses_crlf { "\r\n" } else { "\n" };
    let trailing_newline = text.ends_with('\n');
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    if trailing_newline && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let start = hunk.new_start.min(lines.len());
    let end = (start + hunk.new_count).min(lines.len());
    lines.splice(start..end, hunk.old_lines.iter().cloned());
    let mut out = lines.join(eol);
    if trailing_newline && !lines.is_empty() {
        out.push_str(eol);
    }
    out
}

/// Read working-tree Git status per relative file path for coloring the project tree.
pub fn git_status_map(root: &Path) -> BTreeMap<PathBuf, FileGitStatus> {
    const MAX_STATUS_BYTES: usize = 4 * 1024 * 1024;
    let mut map = BTreeMap::new();
    let Ok(mut child) = read_command(root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .git_spawn()
    else {
        return map;
    };
    let mut stdout = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        let _ = pipe
            .take((MAX_STATUS_BYTES as u64).saturating_add(1))
            .read_to_end(&mut stdout);
    }
    let truncated = stdout.len() > MAX_STATUS_BYTES;
    if truncated {
        stdout.truncate(MAX_STATUS_BYTES);
        let _ = child.kill();
    }
    let Ok(status) = child.wait() else {
        return map;
    };
    if (!truncated && !status.success()) || stdout.is_empty() {
        return map;
    }
    let mut entries = stdout
        .strip_suffix(b"\0")
        .unwrap_or(&stdout)
        .split(|&b| b == 0);
    while let Some(raw) = entries.next() {
        if raw.len() < 4 || raw[2] != b' ' {
            continue;
        }
        let x = raw[0];
        let y = raw[1];
        let path = match os_string(&raw[3..]) {
            Ok(os) => PathBuf::from(os),
            Err(_) => PathBuf::from(String::from_utf8_lossy(&raw[3..]).as_ref()),
        };
        // Renamed / copied porcelain entries include the original path in the next NUL record.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = entries.next();
        }
        let status = if matches!(x, b'U')
            || matches!(y, b'U')
            || (x == b'A' && y == b'A')
            || (x == b'D' && y == b'D')
        {
            FileGitStatus::Conflicted
        } else if x == b'?' && y == b'?' {
            FileGitStatus::Untracked
        } else if x == b'A' && y == b' ' {
            FileGitStatus::Added
        } else if x == b'D' || y == b'D' {
            continue;
        } else {
            FileGitStatus::Modified
        };
        map.insert(path, status);
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_crud_and_security_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();

        create_dir(&root, Path::new("src/nested")).unwrap();
        create_file(&root, Path::new("src/nested/hello.rs")).unwrap();
        write_file(&root, Path::new("src/nested/hello.rs"), "fn main() {}\n").unwrap();

        let content = read_file(&root, Path::new("src/nested/hello.rs")).unwrap();
        assert_eq!(
            content,
            ProjectFileContent::Text {
                content: "fn main() {}\n".to_owned(),
                total_bytes: 13,
                truncated: false,
            }
        );

        rename_entry(
            &root,
            Path::new("src/nested/hello.rs"),
            Path::new("src/nested/app.rs"),
        )
        .unwrap();
        assert!(root.join("src/nested/app.rs").exists());
        assert!(!root.join("src/nested/hello.rs").exists());

        // Binary detection
        fs::write(root.join("bin.dat"), b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR").unwrap();
        assert!(matches!(
            read_file(&root, Path::new("bin.dat")).unwrap(),
            ProjectFileContent::Binary { .. }
        ));

        // Path traversal & .git protection
        assert!(read_file(&root, Path::new("../outside.txt")).is_err());
        assert!(create_file(&root, Path::new(".git/config")).is_err());
        assert!(delete_entry(&root, Path::new(".git")).is_err());

        delete_entry(&root, Path::new("src/nested/app.rs")).unwrap();
        assert!(!root.join("src/nested/app.rs").exists());
        delete_entry(&root, Path::new("src")).unwrap();
        assert!(!root.join("src").exists());
    }

    #[test]
    fn parses_gutter_hunks_and_rolls_back_single_hunk() {
        let patch = "\
@@ -2,2 +2,2 @@
-old two
-old three
+new two
+new three
@@ -6,0 +7,1 @@
+added line
";
        let map = parse_unified_zero_hunks(patch);
        assert_eq!(map.hunks.len(), 2);
        assert_eq!(map.line_kinds.get(&1), Some(&GutterDiffKind::Modified));
        assert_eq!(map.line_kinds.get(&2), Some(&GutterDiffKind::Modified));
        assert_eq!(map.line_kinds.get(&6), Some(&GutterDiffKind::Added));

        let current = "one\nnew two\nnew three\nfour\nfive\nsix\nadded line\n";
        let reverted_mod = rollback_hunk_in_text(current, &map.hunks[0]);
        assert_eq!(
            reverted_mod,
            "one\nold two\nold three\nfour\nfive\nsix\nadded line\n"
        );
        let reverted_add = rollback_hunk_in_text(current, &map.hunks[1]);
        assert_eq!(reverted_add, "one\nnew two\nnew three\nfour\nfive\nsix\n");
    }

    #[cfg(unix)]
    #[test]
    fn delete_entry_removes_directory_symlink_without_deleting_target() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside-target");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), "do not delete\n").unwrap();

        let root = fs::canonicalize(&root).unwrap();
        let outside = fs::canonicalize(&outside).unwrap();
        symlink(&outside, root.join("link-dir")).unwrap();

        delete_entry(&root, Path::new("link-dir")).unwrap();
        assert!(fs::symlink_metadata(root.join("link-dir")).is_err());
        assert!(outside.is_dir());
        assert_eq!(
            fs::read_to_string(outside.join("precious.txt")).unwrap(),
            "do not delete\n"
        );
    }
}
