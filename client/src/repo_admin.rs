//! Repository administration: Clone, Init, Remotes configuration, and Git Worktree management.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

use crate::{
    git::{
        self, LocalChangesCount, WorktreeIdentity, checked, failure, line_content, object_id,
        os_string, run, worktree_identity,
    },
    i18n::{is_zh, tr},
    staging::ChangesHead,
    worktree::WorktreeTarget,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteEntry {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedWorktreeInfo {
    pub path: PathBuf,
    pub head_oid: Option<String>,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub locked: Option<String>,
    pub prunable: Option<String>,
    pub is_main: bool,
}

/// 关联工作树中正在进行的阻塞式 Git 操作类型。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorktreeOpState {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

/// 单个关联工作树的异步轻量状态度量（供 Worktree 面板渐进补全）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorktreeMetrics {
    pub local_changes: Option<LocalChangesCount>,
    /// 相对于主工作树 HEAD 的 `(ahead, behind)` 提交数（主工作树或缺失 OID 时为 `None`）。
    pub ahead_behind_main: Option<(u64, u64)>,
    /// 该工作树当前是否正处于未完成的 Merge/Rebase/Cherry-pick/Revert 状态。
    pub in_progress: Option<WorktreeOpState>,
}

/// 同步/拉平主工作树时可选的 Git 策略。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorktreeSyncStrategy {
    FastForward,
    Rebase,
    Merge,
}

/// 同步基准引用选项（主工作树本地分支、或领先于它的远端跟踪分支）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncBaseOption {
    pub reference: Option<OsString>,
    pub display: String,
    pub oid: String,
    pub is_remote: bool,
}

/// 待同步/拉入的单个提交摘要。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncCommitItem {
    pub oid: String,
    pub subject: String,
    pub author: String,
}

/// 关联工作树与基准分支同步前的完整预览快照。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorktreeSyncPreview {
    pub worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    pub target_branch_display: String,
    pub base: SyncBaseOption,
    pub alternate_base: Option<SyncBaseOption>,
    pub behind_count: u64,
    pub ahead_count: u64,
    pub incoming_commits: Vec<SyncCommitItem>,
    pub local_changes: LocalChangesCount,
    pub has_upstream: bool,
    pub recommended: WorktreeSyncStrategy,
}

/// 执行「同步主工作树」操作后的结果枚举。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorktreeSyncOutcome {
    AlreadyUpToDate,
    FastForwarded {
        new_head_oid: String,
    },
    Rebased {
        new_head_oid: String,
    },
    Merged {
        new_head_oid: String,
    },
    MergeConflict {
        status: Box<crate::merge_ops::MergeStatus>,
        details: String,
    },
    RebaseConflict {
        status: Box<crate::rebase_ops::RebaseStatus>,
        details: String,
    },
    AutostashConflict {
        new_head_oid: String,
        details: String,
    },
}

/// 移除工作树（含可选同时删除分支）的结果。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoveWorktreeOutcome {
    pub branch_deleted: bool,
    pub branch_warning: Option<String>,
}

/// Clone a Git repository into `destination` and return the canonicalized worktree root.
pub fn clone_repository(
    url: &str,
    destination: &Path,
    branch: Option<&str>,
) -> Result<PathBuf, String> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err(tr(
            "请输入有效的远端仓库地址",
            "Enter a valid remote repository URL",
        )
        .into());
    }
    if destination.exists() {
        let mut entries = fs::read_dir(destination).map_err(|e| {
            if is_zh() {
                format!("无法检查目标目录 {}（{e}）", destination.display())
            } else {
                format!(
                    "Could not check the target folder {} ({e})",
                    destination.display()
                )
            }
        })?;
        if entries.next().is_some() {
            return Err(if is_zh() {
                format!(
                    "目标目录 {} 非空，请选择空目录或新路径",
                    destination.display()
                )
            } else {
                format!(
                    "The target folder {} is not empty. Choose an empty folder or a new path.",
                    destination.display()
                )
            });
        }
    }
    let allow_file = is_explicit_local_url(url);
    let mut cmd = bare_git_command(allow_file, Some(destination));
    cmd.args(["clone", "--quiet"]);
    if let Some(branch) = branch.map(str::trim).filter(|b| !b.is_empty()) {
        if branch.starts_with('-') {
            return Err(tr("无效的分支名称", "Invalid branch name").into());
        }
        cmd.args(["--branch", branch]);
    }
    cmd.arg("--")
        .arg(crate::platform::git_location(url))
        .arg(crate::platform::git_path(destination));
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(crate::platform::root_error(
            destination,
            git::redact_urls_in_text(&operation_failure(
                tr("克隆仓库失败", "Could not clone the repository"),
                &output,
            )),
        ));
    }
    git::discover(destination)
}

/// Initialize a new Git repository at `directory` and return the canonicalized worktree root.
pub fn init_repository(directory: &Path, initial_branch: Option<&str>) -> Result<PathBuf, String> {
    if directory.join(".git").exists() {
        return Err(if is_zh() {
            format!(
                "目录 {} 已包含 .git，请直接添加为工作树",
                directory.display()
            )
        } else {
            format!(
                "The folder {} already contains .git. Add it as a worktree instead.",
                directory.display()
            )
        });
    }
    fs::create_dir_all(directory).map_err(|e| {
        if is_zh() {
            format!("无法创建目录 {}（{e}）", directory.display())
        } else {
            format!("Could not create the folder {} ({e})", directory.display())
        }
    })?;
    let mut cmd = bare_git_command(false, Some(directory));
    cmd.args(["init", "--quiet"]);
    if let Some(branch) = initial_branch.map(str::trim).filter(|b| !b.is_empty()) {
        if branch.starts_with('-') {
            return Err(tr("无效的初始分支名", "Invalid initial branch name").into());
        }
        cmd.arg(format!("--initial-branch={branch}"));
    }
    cmd.arg("--").arg(crate::platform::git_path(directory));
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(crate::platform::root_error(
            directory,
            operation_failure(
                tr("初始化仓库失败", "Could not initialize the repository"),
                &output,
            ),
        ));
    }
    git::discover(directory)
}

/// List configured remotes and their fetch/push URLs for `target`.
pub fn list_remotes(target: &WorktreeTarget) -> Result<Vec<RemoteEntry>, String> {
    let checkout = Checkout::read(target)?;
    let out = checked(
        checkout.command().arg("remote"),
        tr("无法读取远端列表", "Could not read the remote list"),
    )?;
    let text = String::from_utf8_lossy(&out);
    let mut remotes = Vec::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let fetch_url = checked(
            checkout.command().args(["remote", "get-url", "--", line]),
            tr(
                "无法读取远端拉取地址",
                "Could not read the remote fetch URL",
            ),
        )
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
        .unwrap_or_default();
        let push_url = checked(
            checkout
                .command()
                .args(["remote", "get-url", "--push", "--", line]),
            tr("无法读取远端推送地址", "Could not read the remote push URL"),
        )
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
        .unwrap_or_else(|_| fetch_url.clone());
        remotes.push(RemoteEntry {
            name: line.to_owned(),
            fetch_url,
            push_url,
        });
    }
    Ok(remotes)
}

/// Add a new named remote to `target`.
pub fn add_remote(target: &WorktreeTarget, name: &str, url: &str) -> Result<(), String> {
    let name = name.trim();
    let url = url.trim();
    if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
        return Err(tr("请输入有效的远端名称", "Enter a valid remote name").into());
    }
    if url.is_empty() || url.starts_with('-') {
        return Err(tr("请输入有效的远端地址", "Enter a valid remote URL").into());
    }
    let checkout = Checkout::read(target)?;
    let output = run(checkout
        .command()
        .args(["remote", "add", "--", name])
        .arg(crate::platform::git_location(url)))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("添加远端失败", "Could not add the remote"),
            &output,
        ));
    }
    Ok(())
}

/// Update fetch (and optionally push) URL for an existing remote.
pub fn set_remote_url(
    target: &WorktreeTarget,
    name: &str,
    fetch_url: &str,
    push_url: Option<&str>,
) -> Result<(), String> {
    let name = name.trim();
    let fetch_url = fetch_url.trim();
    if name.is_empty() || fetch_url.is_empty() || fetch_url.starts_with('-') {
        return Err(tr(
            "请输入有效的远端名称和地址",
            "Enter a valid remote name and URL",
        )
        .into());
    }
    let checkout = Checkout::read(target)?;
    let output = run(checkout
        .command()
        .args(["remote", "set-url", "--", name])
        .arg(crate::platform::git_location(fetch_url)))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("更新远端地址失败", "Could not update the remote URL"),
            &output,
        ));
    }
    if let Some(push) = push_url.map(str::trim).filter(|p| !p.is_empty()) {
        if push.starts_with('-') {
            return Err(tr("请输入有效的推送地址", "Enter a valid push URL").into());
        }
        let output = run(checkout
            .command()
            .args(["remote", "set-url", "--push", "--", name])
            .arg(crate::platform::git_location(push)))?;
        if !output.status.success() {
            return Err(operation_failure(
                tr(
                    "更新远端推送地址失败",
                    "Could not update the remote push URL",
                ),
                &output,
            ));
        }
    }
    Ok(())
}

/// Remove a configured remote by name.
pub fn remove_remote(target: &WorktreeTarget, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.starts_with('-') {
        return Err(tr("无效的远端名称", "Invalid remote name").into());
    }
    let checkout = Checkout::read(target)?;
    let output = run(checkout.command().args(["remote", "remove", "--", name]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("删除远端失败", "Could not delete the remote"),
            &output,
        ));
    }
    Ok(())
}

/// List all Git worktrees associated with the same repository as `target`.
pub fn list_worktrees(target: &WorktreeTarget) -> Result<Vec<LinkedWorktreeInfo>, String> {
    let checkout = Checkout::read(target)?;
    let data = checked(
        checkout
            .command()
            .args(["worktree", "list", "--porcelain", "-z"]),
        tr("无法读取工作树列表", "Could not read the worktree list"),
    )?;
    parse_worktrees_porcelain(&data)
}

/// Create a new linked Git worktree at `path`.
/// If `new_branch` is `Some`, creates that branch at `commit_or_branch`; otherwise checks out `commit_or_branch`.
pub fn add_worktree(
    target: &WorktreeTarget,
    path: &Path,
    new_branch: Option<&str>,
    commit_or_branch: &str,
) -> Result<PathBuf, String> {
    let target_ref = commit_or_branch.trim();
    if target_ref.is_empty() || target_ref.starts_with('-') {
        return Err(tr(
            "请指定有效的目标分支或起始提交",
            "Specify a valid target branch or starting commit",
        )
        .into());
    }
    if path.as_os_str().is_empty() {
        return Err(tr(
            "请输入新工作树的目录路径",
            "Enter the folder path for the new worktree",
        )
        .into());
    }
    let checkout = Checkout::read(target)?;
    let mut cmd = checkout.command();
    cmd.arg("worktree").arg("add");
    if let Some(branch) = new_branch.map(str::trim).filter(|b| !b.is_empty()) {
        if branch.starts_with('-') || branch == "@" {
            return Err(tr("请输入有效的新分支名", "Enter a valid new branch name").into());
        }
        cmd.args(["-b", branch]);
    }
    cmd.arg("--")
        .arg(crate::platform::git_path(path))
        .arg(target_ref);
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("创建关联工作树失败", "Could not create the linked worktree"),
            &output,
        ));
    }
    git::discover(path)
}

/// Lock a linked worktree to prevent accidental pruning or removal.
pub fn lock_worktree(
    target: &WorktreeTarget,
    worktree_path: &Path,
    reason: Option<&str>,
) -> Result<(), String> {
    let checkout = Checkout::read(target)?;
    let mut cmd = checkout.command();
    cmd.args(["worktree", "lock"]);
    if let Some(reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        cmd.args(["--reason", reason]);
    }
    cmd.arg("--").arg(crate::platform::git_path(worktree_path));
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("锁定工作树失败", "Could not lock the worktree"),
            &output,
        ));
    }
    Ok(())
}

/// Unlock a previously locked linked worktree.
pub fn unlock_worktree(target: &WorktreeTarget, worktree_path: &Path) -> Result<(), String> {
    let checkout = Checkout::read(target)?;
    let output = run(checkout
        .command()
        .args(["worktree", "unlock", "--"])
        .arg(crate::platform::git_path(worktree_path)))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("解锁工作树失败", "Could not unlock the worktree"),
            &output,
        ));
    }
    Ok(())
}

/// Remove a linked Git worktree (refuses removing the main worktree).
pub fn remove_worktree(
    target: &WorktreeTarget,
    worktree_path: &Path,
    force: bool,
) -> Result<(), String> {
    let checkout = Checkout::read(target)?;
    let list = list_worktrees(target)?;
    let canonical_target = worktree_path
        .canonicalize()
        .unwrap_or_else(|_| worktree_path.to_path_buf());
    if list
        .first()
        .is_some_and(|main| main.path == canonical_target)
    {
        return Err(tr("不能删除主工作树", "The main worktree cannot be removed").into());
    }
    let mut cmd = checkout.command();
    cmd.args(["worktree", "remove"]);
    if force {
        cmd.arg("--force");
    }
    cmd.arg("--").arg(crate::platform::git_path(worktree_path));
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("删除关联工作树失败", "Could not remove the linked worktree"),
            &output,
        ));
    }
    Ok(())
}

/// Remove a linked Git worktree (refuses removing the main worktree), and optionally delete its branch.
pub fn remove_worktree_with_branch(
    target: &WorktreeTarget,
    worktree_path: &Path,
    force: bool,
    delete_branch: Option<(&str, bool)>,
) -> Result<RemoveWorktreeOutcome, String> {
    remove_worktree(target, worktree_path, force)?;
    let Some((raw_branch, force_branch)) = delete_branch else {
        return Ok(RemoveWorktreeOutcome {
            branch_deleted: false,
            branch_warning: None,
        });
    };
    let trimmed = raw_branch.trim();
    let branch = trimmed.strip_prefix("refs/heads/").unwrap_or(trimmed);
    if branch.is_empty() || branch.starts_with('-') || branch == "@" {
        return Ok(RemoveWorktreeOutcome {
            branch_deleted: false,
            branch_warning: Some(
                tr(
                    "分支名称无效，已仅移除工作树目录",
                    "Invalid branch name. Only the worktree folder was removed.",
                )
                .into(),
            ),
        });
    }
    let checkout = Checkout::read(target)?;
    let flag = if force_branch { "-D" } else { "-d" };
    let output = run(checkout.command().args(["branch", flag, "--", branch]))?;
    if output.status.success() {
        Ok(RemoveWorktreeOutcome {
            branch_deleted: true,
            branch_warning: None,
        })
    } else {
        Ok(RemoveWorktreeOutcome {
            branch_deleted: false,
            branch_warning: Some(operation_failure(
                tr(
                    "工作树已移除，但删除分支失败",
                    "The worktree was removed, but deleting the branch failed",
                ),
                &output,
            )),
        })
    }
}

/// 并发读取工作树列表的本地未提交改动与相对主工作树的提交差，支持上限截断与代次取消。
pub fn read_worktree_metrics(
    worktrees: &[LinkedWorktreeInfo],
    max_items: usize,
    should_cancel: impl Fn() -> bool + Sync,
) -> BTreeMap<PathBuf, WorktreeMetrics> {
    if should_cancel() {
        return BTreeMap::new();
    }
    let main_oid = worktrees
        .iter()
        .find(|w| w.is_main)
        .and_then(|w| w.head_oid.as_deref());
    let cap = max_items.min(32);
    let items: Vec<&LinkedWorktreeInfo> = worktrees
        .iter()
        .filter(|w| !w.bare && w.prunable.is_none() && w.path.is_dir())
        .take(cap)
        .collect();
    if items.is_empty() {
        return BTreeMap::new();
    }

    let worker_count = items.len().min(4);
    let next_index = AtomicUsize::new(0);
    let pairs: Vec<(PathBuf, WorktreeMetrics)> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    if should_cancel() {
                        break;
                    }
                    let idx = next_index.fetch_add(1, Ordering::Relaxed);
                    let Some(wt) = items.get(idx) else {
                        break;
                    };
                    let local_changes = git::read_local_changes_count(&wt.path).ok();
                    if should_cancel() {
                        break;
                    }
                    let in_progress = detect_in_progress_op(&wt.path);
                    if should_cancel() {
                        break;
                    }
                    let ahead_behind_main = if !wt.is_main
                        && let (Some(base), Some(head)) = (main_oid, wt.head_oid.as_deref())
                    {
                        if base == head {
                            Some((0, 0))
                        } else {
                            read_ahead_behind_commits(&wt.path, base, head)
                        }
                    } else {
                        None
                    };
                    local.push((
                        wt.path.clone(),
                        WorktreeMetrics {
                            local_changes,
                            ahead_behind_main,
                            in_progress,
                        },
                    ));
                }
                local
            }));
        }
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    pairs.into_iter().collect()
}

fn read_ahead_behind_commits(root: &Path, base_oid: &str, head_oid: &str) -> Option<(u64, u64)> {
    let range = format!("{base_oid}...{head_oid}");
    let out = checked(
        git::read_command(root).args(["rev-list", "--left-right", "--count", &range]),
        tr(
            "读取工作树提交差异",
            "Could not read the worktree commit difference",
        ),
    )
    .ok()?;
    let text = String::from_utf8_lossy(&out);
    let mut parts = text.split_whitespace();
    let behind = parts.next()?.parse::<u64>().ok()?;
    let ahead = parts.next()?.parse::<u64>().ok()?;
    Some((ahead, behind))
}

/// 快速探测指定工作树目录自身 `git_dir` 是否正处于 Merge/Rebase/Cherry-pick/Revert 进行中状态。
pub fn detect_in_progress_op(root: &Path) -> Option<WorktreeOpState> {
    let identity = worktree_identity(root).ok()?;
    if identity.git_dir.join("rebase-merge").is_dir()
        || identity.git_dir.join("rebase-apply").is_dir()
    {
        return Some(WorktreeOpState::Rebase);
    }
    let has_reftable = identity.git_dir.join("reftable").exists();
    let has_pseudo = |name: &str| -> bool {
        if !has_reftable {
            return identity.git_dir.join(name).exists();
        }
        let spec = format!("{name}^{{commit}}");
        run(git::worktree_command(root, &identity.git_dir).args([
            "rev-parse",
            "--verify",
            "--quiet",
            &spec,
        ]))
        .is_ok_and(|out| out.status.code() == Some(0))
    };
    if has_pseudo("MERGE_HEAD") || identity.git_dir.join("SQUASH_MSG").is_file() {
        return Some(WorktreeOpState::Merge);
    }
    if has_pseudo("CHERRY_PICK_HEAD") {
        return Some(WorktreeOpState::CherryPick);
    }
    if has_pseudo("REVERT_HEAD") {
        return Some(WorktreeOpState::Revert);
    }
    None
}

/// 生成「将指定关联工作树与主工作树/远端基准拉平」的预览信息，包含待拉入提交与推荐策略。
pub fn preview_worktree_sync(
    target: &WorktreeTarget,
    base_ref: Option<&OsStr>,
    base_oid_fallback: Option<&str>,
    main_base_ref: Option<&OsStr>,
    main_base_oid: Option<&str>,
) -> Result<WorktreeSyncPreview, String> {
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let conflicts = checkout.unmerged_paths()?;
    if !conflicts.is_empty() {
        return Err(if is_zh() {
            format!(
                "当前工作树仍有未解决的冲突文件（{}），请先解决冲突",
                join_paths(&conflicts)
            )
        } else {
            format!(
                "The current worktree still has unresolved conflicted files ({}). Resolve them first.",
                join_paths(&conflicts)
            )
        });
    }
    let head = checkout.head()?;
    let head_oid = head.oid.as_deref().ok_or(tr(
        "当前工作树尚无提交，无法同步基准分支",
        "The current worktree has no commits yet, so it cannot be synced with the base branch",
    ))?;
    if base_ref.is_some() && head.branch_ref.as_deref() == base_ref {
        return Err(tr(
            "当前工作树与同步基准处于同一分支，无需同步",
            "The current worktree is on the same branch as the sync base. Nothing to sync.",
        )
        .into());
    }

    let base = resolve_sync_base(&checkout, base_ref, base_oid_fallback)?;
    let target_branch_display = match head.branch_ref.as_deref() {
        Some(raw) => display_ref_name(raw),
        None => format!("detached @ {}", &head_oid[..head_oid.len().min(8)]),
    };

    let alternate_base = if !base.is_remote
        && let Some(local_ref) = &base.reference
        && local_ref.as_encoded_bytes().starts_with(b"refs/heads/")
    {
        probe_ahead_remote_upstream(&checkout, local_ref, &base.oid)
    } else if base.is_remote && (main_base_ref.is_some() || main_base_oid.is_some()) {
        resolve_sync_base(&checkout, main_base_ref, main_base_oid)
            .ok()
            .filter(|alt| alt.reference != base.reference || alt.oid != base.oid)
    } else {
        None
    };

    let (ahead_count, behind_count) = if base.oid == head_oid {
        (0, 0)
    } else {
        read_ahead_behind_commits(&target.root, &base.oid, head_oid).ok_or(tr(
            "无法计算当前工作树与基准分支的提交差",
            "Could not compare commits between the current worktree and the base branch",
        ))?
    };

    let incoming_commits = if behind_count > 0 {
        read_incoming_commits(&checkout, head_oid, &base.oid, 50)?
    } else {
        Vec::new()
    };

    let local_changes = git::read_local_changes_count(&target.root).unwrap_or_default();
    let has_upstream =
        run(checkout
            .command()
            .args(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]))
        .is_ok_and(|out| out.status.success());

    let recommended = if behind_count > 0 && ahead_count == 0 {
        WorktreeSyncStrategy::FastForward
    } else if has_upstream {
        WorktreeSyncStrategy::Merge
    } else {
        WorktreeSyncStrategy::Rebase
    };

    checkout.verify_head(&head)?;
    Ok(WorktreeSyncPreview {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        target_branch_display,
        base,
        alternate_base,
        behind_count,
        ahead_count,
        incoming_commits,
        local_changes,
        has_upstream,
        recommended,
    })
}

/// 按所选策略在当前关联工作树中执行「同步主工作树」操作，并在发生冲突或 autostash 冲突时返回恢复状态。
pub fn execute_worktree_sync(
    preview: &WorktreeSyncPreview,
    strategy: WorktreeSyncStrategy,
    autostash: bool,
) -> Result<WorktreeSyncOutcome, String> {
    let checkout = Checkout::read(&preview.worktree)?;
    if checkout.identity != preview.identity {
        return Err(worktree_changed().into());
    }
    checkout.verify_head(&preview.head)?;
    checkout.ensure_idle()?;
    let conflicts = checkout.unmerged_paths()?;
    if !conflicts.is_empty() {
        return Err(if is_zh() {
            format!(
                "当前工作树仍有未解决的冲突文件（{}），请先处理冲突",
                join_paths(&conflicts)
            )
        } else {
            format!(
                "The current worktree still has unresolved conflicted files ({}). Resolve the conflicts first.",
                join_paths(&conflicts)
            )
        });
    }

    if let Some(ref_name) = &preview.base.reference {
        if exact_ref_oid(&checkout, ref_name)? != preview.base.oid {
            return Err(tr("基准分支已指向新的提交，请重新打开同步预览后重试", "The base branch now points to a new commit. Reopen the sync preview and try again.").into());
        }
    } else if commit_oid(&checkout, OsStr::new(&preview.base.oid))? != preview.base.oid {
        return Err(tr(
            "基准提交已失效，请重新打开同步预览后重试",
            "The base commit is no longer valid. Reopen the sync preview and try again.",
        )
        .into());
    }

    if preview.behind_count == 0 {
        return Ok(WorktreeSyncOutcome::AlreadyUpToDate);
    }

    let old_head_oid = preview.head.oid.as_deref().ok_or(tr(
        "当前工作树尚无提交，无法同步基准分支",
        "The current worktree has no commits yet, so it cannot be synced with the base branch",
    ))?;

    match strategy {
        WorktreeSyncStrategy::FastForward => {
            if preview.ahead_count > 0 {
                return Err(
                    tr("当前工作树包含本地领先提交，无法直接快进合并，请选择 Rebase 或 Merge", "The current worktree has local commits ahead, so it cannot fast-forward. Choose Rebase or Merge.").into(),
                );
            }
            if autostash && preview.local_changes.files > 0 {
                let mut cmd = checkout.write_command();
                cmd.args(["rebase", "--autostash", &preview.base.oid]);
                let output = run(&mut cmd)?;
                return finish_sync_rebase(
                    &checkout,
                    &preview.worktree,
                    old_head_oid,
                    true,
                    output,
                );
            }
            let mut cmd = checkout.write_command();
            cmd.args(["merge", "--ff-only"]);
            if let Some(ref_name) = &preview.base.reference {
                cmd.arg(ref_name);
            } else {
                cmd.arg(&preview.base.oid);
            }
            let output = run(&mut cmd)?;
            if !output.status.success() {
                return Err(operation_failure(
                    tr(
                        "无法快进同步主工作树",
                        "Could not fast-forward sync the main worktree",
                    ),
                    &output,
                ));
            }
            let new_head_oid = checkout.head()?.oid.ok_or(tr(
                "同步后无法读取当前 HEAD",
                "Could not read the current HEAD after syncing",
            ))?;
            if new_head_oid == old_head_oid {
                Ok(WorktreeSyncOutcome::AlreadyUpToDate)
            } else {
                Ok(WorktreeSyncOutcome::FastForwarded { new_head_oid })
            }
        }
        WorktreeSyncStrategy::Rebase => {
            let mut cmd = checkout.write_command();
            cmd.arg("rebase");
            if autostash {
                cmd.arg("--autostash");
            }
            cmd.arg(&preview.base.oid);
            let output = run(&mut cmd)?;
            finish_sync_rebase(&checkout, &preview.worktree, old_head_oid, false, output)
        }
        WorktreeSyncStrategy::Merge => {
            let mut cmd = checkout.write_command();
            if let Some(branch_ref) = preview.head.branch_ref.as_deref()
                && let Some(branch_name) =
                    branch_ref.as_encoded_bytes().strip_prefix(b"refs/heads/")
                && let Ok(name_os) = os_string(branch_name)
            {
                let mut clear_opt = OsString::from("branch.");
                clear_opt.push(&name_os);
                clear_opt.push(".mergeoptions=");
                cmd.arg("-c").arg(clear_opt);
            }
            cmd.args(["merge", "--no-edit"]);
            if let Some(ref_name) = &preview.base.reference {
                cmd.arg(ref_name);
            } else {
                cmd.arg(&preview.base.oid);
            }
            let output = run(&mut cmd)?;
            if output.status.success() {
                let new_head_oid = checkout.head()?.oid.ok_or(tr(
                    "合并后无法读取当前 HEAD",
                    "Could not read the current HEAD after merging",
                ))?;
                if new_head_oid == old_head_oid {
                    return Ok(WorktreeSyncOutcome::AlreadyUpToDate);
                }
                if new_head_oid == preview.base.oid {
                    return Ok(WorktreeSyncOutcome::FastForwarded { new_head_oid });
                }
                return Ok(WorktreeSyncOutcome::Merged { new_head_oid });
            }
            if let Some(status) = crate::merge_ops::read_state(&preview.worktree)? {
                return Ok(WorktreeSyncOutcome::MergeConflict {
                    status: Box::new(status),
                    details: command_details(&output),
                });
            }
            Err(operation_failure(
                tr(
                    "Merge 同步主工作树失败",
                    "Could not merge-sync the main worktree",
                ),
                &output,
            ))
        }
    }
}

fn finish_sync_rebase(
    checkout: &Checkout,
    target: &WorktreeTarget,
    old_head_oid: &str,
    fast_forward: bool,
    output: Output,
) -> Result<WorktreeSyncOutcome, String> {
    if let Some(status) = crate::rebase_ops::read_state(target)? {
        return Ok(WorktreeSyncOutcome::RebaseConflict {
            status: Box::new(status),
            details: command_details(&output),
        });
    }
    let has_unmerged = !checkout.unmerged_paths()?.is_empty();
    if has_unmerged || crate::rebase_ops::is_autostash_conflict_output(&output, has_unmerged) {
        let new_head_oid = checkout.head()?.oid.unwrap_or_default();
        return Ok(WorktreeSyncOutcome::AutostashConflict {
            new_head_oid,
            details: command_details(&output),
        });
    }
    if output.status.success() {
        let new_head_oid = checkout.head()?.oid.ok_or(tr(
            "同步后无法读取当前 HEAD",
            "Could not read the current HEAD after syncing",
        ))?;
        if new_head_oid == old_head_oid {
            return Ok(WorktreeSyncOutcome::AlreadyUpToDate);
        }
        return Ok(if fast_forward {
            WorktreeSyncOutcome::FastForwarded { new_head_oid }
        } else {
            WorktreeSyncOutcome::Rebased { new_head_oid }
        });
    }
    Err(operation_failure(
        if fast_forward {
            tr(
                "快进同步主工作树失败",
                "Could not fast-forward sync the main worktree",
            )
        } else {
            tr(
                "Rebase 同步主工作树失败",
                "Could not rebase-sync the main worktree",
            )
        },
        &output,
    ))
}

fn resolve_sync_base(
    checkout: &Checkout,
    reference: Option<&OsStr>,
    oid_fallback: Option<&str>,
) -> Result<SyncBaseOption, String> {
    if let Some(reference) = reference {
        let oid = exact_ref_oid(checkout, reference)?;
        let raw = reference.to_string_lossy();
        let is_remote = raw.starts_with("refs/remotes/");
        return Ok(SyncBaseOption {
            reference: Some(reference.to_os_string()),
            display: display_ref_name(reference),
            oid,
            is_remote,
        });
    }
    if let Some(raw_oid) = oid_fallback.map(str::trim).filter(|o| !o.is_empty()) {
        let oid = commit_oid(checkout, OsStr::new(raw_oid))?;
        let short = &oid[..oid.len().min(8)];
        return Ok(SyncBaseOption {
            reference: None,
            display: if is_zh() {
                format!("主工作树 ({short})")
            } else {
                format!("Main worktree ({short})")
            },
            oid,
            is_remote: false,
        });
    }
    Err(tr(
        "未找到主工作树的基准分支或提交",
        "Could not find a base branch or commit for the main worktree",
    )
    .into())
}

fn probe_ahead_remote_upstream(
    checkout: &Checkout,
    local_ref: &OsStr,
    local_oid: &str,
) -> Option<SyncBaseOption> {
    let data = checked(
        checkout
            .command()
            .args(["for-each-ref", "--format=%(upstream)", "--"])
            .arg(local_ref),
        tr(
            "读取基准分支上游配置",
            "Could not read the base branch upstream config",
        ),
    )
    .ok()?;
    let upstream_bytes = data.strip_suffix(b"\n").unwrap_or(&data);
    let upstream_bytes = upstream_bytes.strip_suffix(b"\r").unwrap_or(upstream_bytes);
    if upstream_bytes.is_empty() {
        return None;
    }
    let upstream_ref = os_string(upstream_bytes).ok()?;
    let remote_oid = exact_ref_oid(checkout, &upstream_ref).ok()?;
    if remote_oid == local_oid {
        return None;
    }
    let count_out = checked(
        checkout
            .command()
            .args(["rev-list", "--count", &format!("{local_oid}..{remote_oid}")]),
        tr(
            "比较本地与远端基准提交差",
            "Could not compare local and remote base commits",
        ),
    )
    .ok()?;
    let ahead_commits = String::from_utf8_lossy(&count_out)
        .trim()
        .parse::<u64>()
        .ok()?;
    if ahead_commits == 0 {
        return None;
    }
    Some(SyncBaseOption {
        display: display_ref_name(&upstream_ref),
        reference: Some(upstream_ref),
        oid: remote_oid,
        is_remote: true,
    })
}

fn read_incoming_commits(
    checkout: &Checkout,
    head_oid: &str,
    base_oid: &str,
    limit: usize,
) -> Result<Vec<SyncCommitItem>, String> {
    let range = format!("{head_oid}..{base_oid}");
    let limit_arg = format!("--max-count={limit}");
    let data = checked(
        checkout.command().args([
            "log",
            &limit_arg,
            "--no-show-signature",
            "--no-color",
            "-z",
            "--format=%H%x00%s%x00%an",
            &range,
            "--",
        ]),
        tr(
            "读取待拉入提交列表",
            "Could not read the list of commits to pull in",
        ),
    )?;
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let stripped = data.strip_suffix(b"\0").unwrap_or(&data);
    let mut parts = stripped.split(|&b| b == 0);
    let mut items = Vec::new();
    while let Some(raw_oid) = parts.next() {
        let oid = object_id(raw_oid)?;
        let subject = parts
            .next()
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .ok_or_else(|| {
                tr(
                    "Git 返回了不完整的提交列表",
                    "Git returned an incomplete commit list",
                )
                .to_owned()
            })?;
        let author = parts
            .next()
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .ok_or_else(|| {
                tr(
                    "Git 返回了不完整的提交列表",
                    "Git returned an incomplete commit list",
                )
                .to_owned()
            })?;
        items.push(SyncCommitItem {
            oid,
            subject,
            author,
        });
    }
    Ok(items)
}

fn display_ref_name(reference: &OsStr) -> String {
    let raw = reference.to_string_lossy();
    raw.strip_prefix("refs/heads/")
        .or_else(|| raw.strip_prefix("refs/remotes/"))
        .unwrap_or(&raw)
        .to_owned()
}

/// Prune stale worktree administrative files (`git worktree prune`).
pub fn prune_worktrees(target: &WorktreeTarget) -> Result<(), String> {
    let checkout = Checkout::read(target)?;
    let output = run(checkout.command().args(["worktree", "prune"]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr(
                "清理失效工作树记录失败",
                "Could not clean up stale worktree records",
            ),
            &output,
        ));
    }
    Ok(())
}

fn parse_worktrees_porcelain(data: &[u8]) -> Result<Vec<LinkedWorktreeInfo>, String> {
    let mut result = Vec::new();
    let mut current: Option<LinkedWorktreeInfo> = None;

    for token in data.split(|&b| b == 0) {
        if token.is_empty() {
            if let Some(item) = current.take() {
                result.push(item);
            }
            continue;
        }
        if let Some(raw_path) = token.strip_prefix(b"worktree ") {
            if let Some(item) = current.take() {
                result.push(item);
            }
            let path = PathBuf::from(os_string(raw_path)?);
            let canonical = path.canonicalize().unwrap_or(path);
            current = Some(LinkedWorktreeInfo {
                path: canonical,
                head_oid: None,
                branch: None,
                bare: false,
                detached: false,
                locked: None,
                prunable: None,
                is_main: result.is_empty(),
            });
        } else if let Some(item) = current.as_mut() {
            if let Some(head) = token.strip_prefix(b"HEAD ") {
                item.head_oid = Some(String::from_utf8_lossy(head).into_owned());
            } else if let Some(branch) = token.strip_prefix(b"branch ") {
                let text = String::from_utf8_lossy(branch);
                item.branch = Some(text.strip_prefix("refs/heads/").unwrap_or(&text).to_owned());
            } else if token == b"bare" {
                item.bare = true;
            } else if token == b"detached" {
                item.detached = true;
            } else if token == b"locked" {
                item.locked = Some(String::new());
            } else if let Some(reason) = token.strip_prefix(b"locked ") {
                item.locked = Some(String::from_utf8_lossy(reason).into_owned());
            } else if token == b"prunable" {
                item.prunable = Some(String::new());
            } else if let Some(reason) = token.strip_prefix(b"prunable ") {
                item.prunable = Some(String::from_utf8_lossy(reason).into_owned());
            }
        }
    }
    if let Some(item) = current {
        result.push(item);
    }
    Ok(result)
}

struct Checkout {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
}

impl Checkout {
    fn read(target: &WorktreeTarget) -> Result<Self, String> {
        let identity = worktree_identity(&target.root)?;
        Ok(Self {
            worktree: target.clone(),
            identity,
        })
    }

    fn command(&self) -> Command {
        let mut cmd = git::worktree_command(&self.worktree.root, &self.identity.git_dir);
        cmd.env("GIT_NO_REPLACE_OBJECTS", "1").env("LC_ALL", "C");
        cmd
    }

    fn write_command(&self) -> Command {
        let mut cmd = self.command();
        cmd.env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .args(["-c", "core.editor=true", "-c", "submodule.recurse=false"]);
        cmd
    }

    fn head(&self) -> Result<ChangesHead, String> {
        let head = run(self.command().args(["symbolic-ref", "--quiet", "HEAD"]))?;
        let branch_ref = match head.status.code() {
            Some(0) => Some(os_string(line_content(&head.stdout)?)?),
            Some(1) => None,
            _ => {
                return Err(failure(
                    tr("无法读取当前分支", "Could not read the current branch"),
                    &head,
                ));
            }
        };
        let oid = run(self
            .command()
            .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]))?;
        let oid = match oid.status.code() {
            Some(0) => Some(object_id(line_content(&oid.stdout)?)?),
            Some(1) if branch_ref.is_some() => None,
            _ => {
                return Err(failure(
                    tr("无法读取当前提交", "Could not read the current commit"),
                    &oid,
                ));
            }
        };
        Ok(ChangesHead { branch_ref, oid })
    }

    fn verify_head(&self, expected: &ChangesHead) -> Result<(), String> {
        if worktree_identity(&self.worktree.root)? != self.identity || &self.head()? != expected {
            return Err(worktree_changed().into());
        }
        Ok(())
    }

    fn pseudo_ref_oid(&self, name: &str) -> Result<Option<String>, String> {
        if !self.identity.git_dir.join("reftable").exists()
            && matches!(
                fs::symlink_metadata(self.identity.git_dir.join(name)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
        {
            return Ok(None);
        }
        let spec = format!("{name}^{{commit}}");
        let output = run(self
            .command()
            .args(["rev-parse", "--verify", "--quiet", &spec]))?;
        match output.status.code() {
            Some(0) => Ok(Some(object_id(line_content(&output.stdout)?)?)),
            Some(1) => Ok(None),
            _ => Err(failure(
                &if is_zh() {
                    format!("无法读取 {name}")
                } else {
                    format!("Could not read {name}")
                },
                &output,
            )),
        }
    }

    fn ensure_idle(&self) -> Result<(), String> {
        if self.identity.git_dir.join("rebase-merge").is_dir()
            || self.identity.git_dir.join("rebase-apply").is_dir()
        {
            return Err(tr("当前工作树已有进行中的 Rebase，请先继续、跳过或中止", "A rebase is already in progress in this worktree. Continue, skip or abort it first.").into());
        }
        for pseudo in ["CHERRY_PICK_HEAD", "MERGE_HEAD", "REVERT_HEAD"] {
            if self.pseudo_ref_oid(pseudo)?.is_some() {
                return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first.").into());
            }
        }
        if self.identity.git_dir.join("SQUASH_MSG").is_file()
            || self.identity.git_dir.join("sequencer").exists()
        {
            return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first.").into());
        }
        Ok(())
    }

    fn unmerged_paths(&self) -> Result<Vec<PathBuf>, String> {
        let output = checked(
            self.command().args(["ls-files", "--unmerged", "-z", "--"]),
            tr("无法检查工作树冲突", "Could not check worktree conflicts"),
        )?;
        let set: BTreeSet<OsString> = output
            .split(|&byte| byte == 0)
            .filter(|row| !row.is_empty())
            .map(|row| {
                let (_, path) = git::split_at_byte(row, b'\t').ok_or(tr(
                    "Git 返回了无效的冲突路径",
                    "Git returned an invalid conflict path",
                ))?;
                os_string(path)
            })
            .collect::<Result<_, _>>()?;
        Ok(set.into_iter().map(PathBuf::from).collect())
    }
}

fn worktree_changed() -> &'static str {
    tr(
        "工作树、当前分支或 HEAD 已变更，请重新核对操作",
        "The worktree, current branch or HEAD changed. Check the operation and try again.",
    )
}

fn exact_ref_oid(checkout: &Checkout, reference: &OsStr) -> Result<String, String> {
    let output = checked(
        checkout
            .command()
            .args(["show-ref", "--verify", "--hash", "--"])
            .arg(reference),
        tr(
            "无法读取基准分支引用",
            "Could not read the base branch reference",
        ),
    )?;
    object_id(line_content(&output)?)
}

fn commit_oid(checkout: &Checkout, spec: &OsStr) -> Result<String, String> {
    let mut query = spec.to_os_string();
    query.push("^{commit}");
    let output = checked(
        checkout
            .command()
            .args(["rev-parse", "--verify", "--"])
            .arg(&query),
        tr("无法解析基准提交", "Could not resolve the base commit"),
    )?;
    object_id(line_content(&output)?)
}

fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(if is_zh() { "、" } else { ", " })
}

fn command_details(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.trim().to_owned()
}

/// 判断克隆地址是否为显式本地路径或 `file://` URL（仅此时才允许 `protocol.file.allow=always`，
/// 防止恶意远端仓库通过子模块 `file://` 协议读取本地任意仓库）。
fn is_explicit_local_url(url: &str) -> bool {
    if url.starts_with("file://") {
        return true;
    }
    if url.contains("://") {
        return false;
    }
    // 排除 SCP 风格 SSH 地址（如 `git@github.com:org/repo.git`），仅放行本地路径。
    let path = Path::new(url);
    path.is_absolute() || url.starts_with("./") || url.starts_with("../") || path.exists()
}

fn bare_git_command(allow_file_protocol: bool, target_path: Option<&Path>) -> Command {
    let mut cmd = crate::git_env::command_for_path(target_path);
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    for variable in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        cmd.env_remove(variable);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .args([
            "--no-pager",
            "-c",
            "color.ui=false",
            "-c",
            "http.lowSpeedLimit=1000",
            "-c",
            "http.lowSpeedTime=30",
        ]);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        );
    }
    if allow_file_protocol {
        cmd.args(["-c", "protocol.file.allow=always"]);
    }
    cmd
}

fn operation_failure(task: &str, output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        return if is_zh() {
            format!("{task}（{stderr}）")
        } else {
            format!("{task} ({stderr})")
        };
    }
    failure(task, output)
}
