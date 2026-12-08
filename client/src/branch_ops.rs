//! Explicit Git branch mutations and previews for single-ref Pull and Push.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::{Command, Output};

use crate::git::{
    WorktreeIdentity, checked, commit_oid, failure, is_oid, line_content, object_id, os_string,
    read_command, ref_exists, run, split_at_byte, worktree_identity,
};
use crate::i18n::{is_zh, tr};
use crate::worktree::WorktreeTarget;

mod remote;

pub use remote::{
    PullStrategy, PushOptions, RemoteFailure, RemoteOperation, RemoteOutcome, RemotePreview,
    RemoteProgress, preview_pull, preview_pull_branch, preview_push, preview_push_branch,
    run_remote, run_remote_with_options, run_remote_with_progress,
};

const HEADS: &[u8] = b"refs/heads/";
const REMOTES: &[u8] = b"refs/remotes/";
const TAGS: &[u8] = b"refs/tags/";
fn stale() -> &'static str {
    tr(
        "工作树、分支或操作目标已变更，请刷新后重试",
        "The worktree, branch or operation target changed. Refresh and try again.",
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct WorktreeState {
    target: WorktreeTarget,
    identity: WorktreeIdentity,
    branch_ref: Option<OsString>,
    head_oid: Option<String>,
}

impl WorktreeState {
    fn read(target: &WorktreeTarget) -> Result<Self, String> {
        let root = &target.root;
        let identity = worktree_identity(root)?;
        let head = run(read_command(root).args(["symbolic-ref", "--quiet", "HEAD"]))?;
        let branch_ref = match head.status.code() {
            Some(0) => {
                let name = line_content(&head.stdout)?;
                if !name.starts_with(HEADS) {
                    return Err(tr(
                        "HEAD 没有指向本地分支",
                        "HEAD does not point to a local branch",
                    )
                    .into());
                }
                Some(os_string(name)?)
            }
            Some(1) => None,
            _ => return Err(failure(tr("无法读取 HEAD", "Could not read HEAD"), &head)),
        };
        let head_oid = match branch_ref.as_deref() {
            Some(reference) if !ref_exists(root, reference)? => None,
            Some(reference) => Some(commit_oid(root, reference)?),
            None => Some(commit_oid(root, OsStr::new("HEAD"))?),
        };
        Ok(Self {
            target: target.clone(),
            identity,
            branch_ref,
            head_oid,
        })
    }

    fn verify(&self) -> Result<(), String> {
        if self.reread()? != *self {
            return Err(stale().into());
        }
        Ok(())
    }

    fn reread(&self) -> Result<Self, String> {
        let current = Self::read(&self.target)?;
        if current.identity != self.identity {
            return Err(stale().into());
        }
        Ok(current)
    }

    fn command(&self) -> Command {
        crate::git::worktree_command(&self.target.root, &self.identity.git_dir)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalBranch {
    pub name: OsString,
    pub reference: OsString,
    pub oid: String,
    pub upstream: Option<OsString>,
    pub ahead: usize,
    pub behind: usize,
    pub upstream_gone: bool,
    pub worktree_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteBranch {
    /// Full short name including remote prefix, e.g. `origin/main`.
    pub name: String,
    /// Remote name, e.g. `origin`.
    pub remote: String,
    /// Branch name on the remote without remote prefix, e.g. `main` or `fix/foo`.
    pub short_name: String,
    /// Full reference name, e.g. `refs/remotes/origin/main`.
    pub reference: OsString,
    pub oid: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TagBranch {
    pub name: String,
    pub reference: OsString,
    pub oid: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BranchSnapshot {
    state: WorktreeState,
    branches: Vec<LocalBranch>,
    remote_branches: Vec<RemoteBranch>,
    tags: Vec<TagBranch>,
}

impl BranchSnapshot {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.state.target
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.state.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.state.head_oid.as_deref()
    }

    pub fn branches(&self) -> &[LocalBranch] {
        &self.branches
    }

    pub fn remote_branches(&self) -> &[RemoteBranch] {
        &self.remote_branches
    }

    pub fn tags(&self) -> &[TagBranch] {
        &self.tags
    }
}

pub fn read_branches(target: &WorktreeTarget) -> Result<BranchSnapshot, String> {
    let state = WorktreeState::read(target)?;
    let remotes = configured_remotes(&state);
    let output = checked(
        state.command().env("LC_ALL", "C").args([
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(symref)%00%(upstream)%00%(upstream:track,nobracket)%00%(worktreepath)%00",
            "--",
            "refs/heads/",
            "refs/remotes/",
            "refs/tags/",
        ]),
        tr("无法读取分支与标签", "Could not read branches and tags"),
    )?;
    // Git appends a newline even with a NUL-delimited format. A worktree path
    // can itself contain newlines, so consume the separator after the fields.
    let mut remaining = output.as_slice();
    let mut branches = Vec::new();
    let mut remote_branches = Vec::new();
    let mut tags = Vec::new();
    while !remaining.is_empty() {
        let mut next = || {
            let (field, tail) = split_at_byte(remaining, 0).ok_or(tr(
                "Git 返回了不完整的分支记录",
                "Git returned an incomplete branch record",
            ))?;
            remaining = tail;
            Ok::<_, String>(field)
        };
        let reference = next()?;
        let oid_raw = next()?;
        let peeled_raw = next()?;
        let symref = next()?;
        let upstream = next()?;
        let upstream_track = next()?;
        let worktree_path = next()?;
        remaining = remaining
            .strip_prefix(b"\n")
            .or_else(|| remaining.strip_prefix(b"\r\n"))
            .ok_or(tr(
                "Git 返回了不完整的分支记录",
                "Git returned an incomplete branch record",
            ))?;

        if !symref.is_empty() {
            continue;
        }

        if let Some(local_name) = reference.strip_prefix(HEADS) {
            let (ahead, behind, upstream_gone) = parse_upstream_track(upstream_track);
            branches.push(LocalBranch {
                name: os_string(local_name)?,
                reference: os_string(reference)?,
                oid: object_id(oid_raw)?,
                upstream: optional_os(upstream)?,
                ahead,
                behind,
                upstream_gone,
                worktree_path: optional_os(worktree_path)?
                    .map(PathBuf::from)
                    .map(|path| path.canonicalize().unwrap_or(path)),
            });
        } else if let Some(remote_tail) = reference.strip_prefix(REMOTES) {
            let full_short = String::from_utf8_lossy(remote_tail).into_owned();
            let Some((remote, short_name)) = split_remote_branch(&full_short, &remotes) else {
                continue;
            };
            // 仅排除 `<remote>/HEAD` 指针，不误伤名为 `feature/HEAD` 的真实分支。
            if short_name.is_empty() || short_name == "HEAD" {
                continue;
            }
            remote_branches.push(RemoteBranch {
                name: full_short.clone(),
                remote: remote.to_owned(),
                short_name: short_name.to_owned(),
                reference: os_string(reference)?,
                oid: object_id(oid_raw)?,
            });
        } else if let Some(tag_tail) = reference.strip_prefix(TAGS) {
            let target_oid = if is_oid(peeled_raw) {
                peeled_raw
            } else {
                oid_raw
            };
            if !is_oid(target_oid) {
                continue;
            }
            tags.push(TagBranch {
                name: String::from_utf8_lossy(tag_tail).into_owned(),
                reference: os_string(reference)?,
                oid: object_id(target_oid)?,
            });
        }
    }
    Ok(BranchSnapshot {
        state,
        branches,
        remote_branches,
        tags,
    })
}

pub fn create_branch(
    snapshot: &BranchSnapshot,
    name: &str,
    start_oid: Option<&str>,
    checkout: bool,
) -> Result<(), String> {
    if name.is_empty() || name.starts_with('-') || name == "@" {
        return Err(tr("请输入有效的新分支名", "Enter a valid new branch name").into());
    }
    let state = &snapshot.state;
    state.verify()?;
    let checked_name = checked(
        state.command().args(["check-ref-format", "--branch", name]),
        tr("无效的分支名", "Invalid branch name"),
    )?;
    if line_content(&checked_name)? != name.as_bytes() || name == "@" {
        return Err(tr("请输入新的分支名", "Enter a new branch name").into());
    }
    let start = start_oid
        .or(snapshot.head_oid())
        .ok_or(tr("工作树尚无提交", "The worktree has no commits yet"))?;
    if !is_oid(start.as_bytes()) {
        return Err(tr(
            "分支起点需要完整的提交 ID",
            "The branch start point needs a full commit ID",
        )
        .into());
    }
    let start = commit_oid(&state.target.root, OsStr::new(start))?;
    state.verify()?;
    let reference = OsString::from(format!("refs/heads/{name}"));
    let existed = ref_exists(&state.target.root, &reference)?;

    let mut command = state.command();
    if checkout {
        switch_command(&mut command).args(["--no-track", "--create", name, "--", &start]);
    } else {
        command.args(["branch", "--no-track", "--", name, &start]);
    }
    let output = run(&mut command)?;
    if output.status.success() {
        return Ok(());
    }
    if !existed
        && let Ok(current) = state.reread()
        && let Ok(oid) = exact_ref_oid(&current, &reference)
    {
        let action = if checkout && current.branch_ref.as_deref() == Some(reference.as_os_str()) {
            if is_zh() {
                format!("已创建并切换到分支 {name}（{oid}）")
            } else {
                format!("Created and switched to branch {name} ({oid})")
            }
        } else {
            if is_zh() {
                format!("分支 {name} 已存在（{oid}）")
            } else {
                format!("Branch {name} already exists ({oid})")
            }
        };
        let detail = operation_failure(
            tr("Git 随后报告错误", "Git then reported an error"),
            &output,
        );
        return Err(if is_zh() {
            format!("{action}。{detail}")
        } else {
            format!("{action}. {detail}")
        });
    }
    Err(operation_failure(
        tr("无法创建分支", "Could not create the branch"),
        &output,
    ))
}

pub fn switch_branch(snapshot: &BranchSnapshot, reference: &OsStr) -> Result<(), String> {
    let branch = snapshot
        .branches
        .iter()
        .find(|branch| branch.reference == reference)
        .ok_or(tr(
            "请选择列表中的本地分支",
            "Choose a local branch from the list",
        ))?;
    // These are valid file-based refs but have another meaning to `git switch`.
    if branch.name == "-" || branch.name == "@" {
        return Err(tr(
            "此分支名与 Git 的切换简写冲突",
            "This branch name conflicts with Git's checkout shorthand",
        )
        .into());
    }
    let state = &snapshot.state;
    state.verify()?;
    if exact_ref_oid(state, reference)? != branch.oid {
        return Err(stale().into());
    }
    let mut command = state.command();
    let output = run(switch_command(&mut command).arg("--").arg(&branch.name))?;
    if output.status.success() {
        return Ok(());
    }
    if let Ok(current) = state.reread()
        && current.branch_ref.as_deref() == Some(reference)
        && let Some(oid) = current.head_oid
    {
        return Err(if is_zh() {
            format!(
                "当前已在分支 {}（{oid}）。{}",
                branch.name.to_string_lossy(),
                operation_failure(
                    tr(
                        "Git 在切换后报告错误",
                        "Git reported an error after switching"
                    ),
                    &output
                ),
            )
        } else {
            format!(
                "Already on branch {} ({oid}). {}",
                branch.name.to_string_lossy(),
                operation_failure(
                    tr(
                        "Git 在切换后报告错误",
                        "Git reported an error after switching"
                    ),
                    &output
                ),
            )
        });
    }
    Err(operation_failure(
        tr("无法切换分支", "Could not switch branches"),
        &output,
    ))
}

/// Create a local branch directly from an explicit commit OID on `target`.
pub fn create_branch_at_commit(
    target: &WorktreeTarget,
    name: &str,
    start_oid: &str,
    checkout: bool,
) -> Result<(), String> {
    let snapshot = read_branches(target)?;
    create_branch(&snapshot, name, Some(start_oid), checkout)
}

/// Rename a local branch after verifying the worktree and branch tip have not moved.
pub fn rename_branch(
    snapshot: &BranchSnapshot,
    reference: &OsStr,
    new_name: &str,
) -> Result<(), String> {
    let branch = snapshot
        .branches
        .iter()
        .find(|branch| branch.reference == reference)
        .ok_or(tr(
            "请选择列表中的本地分支",
            "Choose a local branch from the list",
        ))?;
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name == "@" || new_name == "-" {
        return Err(tr("请输入有效的新分支名", "Enter a valid new branch name").into());
    }
    let state = &snapshot.state;
    state.verify()?;
    if exact_ref_oid(state, reference)? != branch.oid {
        return Err(stale().into());
    }
    let checked_name = checked(
        state
            .command()
            .args(["check-ref-format", "--branch", new_name]),
        tr("无效的分支名", "Invalid branch name"),
    )?;
    if line_content(&checked_name)? != new_name.as_bytes() {
        return Err(tr("请输入有效的新分支名", "Enter a valid new branch name").into());
    }
    let new_ref = OsString::from(format!("refs/heads/{new_name}"));
    if new_ref == branch.reference {
        return Err(tr(
            "新分支名与当前名称相同",
            "The new branch name is the same as the current name",
        )
        .into());
    }
    if ref_exists(&state.target.root, &new_ref)? {
        return Err(if is_zh() {
            format!("分支 {new_name} 已存在")
        } else {
            format!("Branch {new_name} already exists")
        });
    }
    let output = run(state
        .command()
        .args(["branch", "-m", "--"])
        .arg(&branch.name)
        .arg(new_name))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法重命名分支", "Could not rename the branch"),
            &output,
        ));
    }
    Ok(())
}

/// Delete a local branch. Refuses checked-out branches (in this or any linked worktree).
pub fn delete_branch(
    snapshot: &BranchSnapshot,
    reference: &OsStr,
    force: bool,
) -> Result<(), String> {
    let branch = snapshot
        .branches
        .iter()
        .find(|branch| branch.reference == reference)
        .ok_or(tr(
            "请选择列表中的本地分支",
            "Choose a local branch from the list",
        ))?;
    let state = &snapshot.state;
    state.verify()?;
    if state.branch_ref.as_deref() == Some(reference) {
        return Err(tr(
            "无法删除当前正在检出的分支",
            "Cannot delete the currently checked-out branch",
        )
        .into());
    }
    if let Some(path) = &branch.worktree_path {
        return Err(if is_zh() {
            format!("分支已在工作树 {} 中检出，无法删除", path.display())
        } else {
            format!(
                "The branch is checked out in worktree {}, so it cannot be deleted",
                path.display()
            )
        });
    }
    if exact_ref_oid(state, reference)? != branch.oid {
        return Err(stale().into());
    }
    let flag = if force { "-D" } else { "-d" };
    let output = run(state
        .command()
        .args(["branch", flag, "--"])
        .arg(&branch.name))?;
    if !output.status.success() {
        return Err(operation_failure(
            if force {
                tr("无法强制删除分支", "Could not force-delete the branch")
            } else {
                tr(
                    "无法删除分支（如分支尚未合并，可在确认后选择强制删除）",
                    "Could not delete the branch (if it is not merged, you can force-delete it after confirming)",
                )
            },
            &output,
        ));
    }
    Ok(())
}

/// List remote-tracking branches (excluding symbolic `<remote>/HEAD`) as short names like `origin/main`.
pub fn list_remote_branches(target: &WorktreeTarget) -> Result<Vec<String>, String> {
    let state = WorktreeState::read(target)?;
    let remotes = configured_remotes(&state);
    let output = checked(
        state.command().args([
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)%00%(symref)%00",
            "--",
            "refs/remotes/",
        ]),
        tr("无法读取远端分支", "Could not read remote branches"),
    )?;
    let mut remaining = output.as_slice();
    let mut branches = Vec::new();
    while !remaining.is_empty() {
        let (name, tail) = split_at_byte(remaining, 0).ok_or(tr(
            "Git 返回了不完整的远端分支记录",
            "Git returned an incomplete remote branch record",
        ))?;
        let (symref, tail) = split_at_byte(tail, 0).ok_or(tr(
            "Git 返回了不完整的远端分支记录",
            "Git returned an incomplete remote branch record",
        ))?;
        remaining = tail
            .strip_prefix(b"\n")
            .or_else(|| tail.strip_prefix(b"\r\n"))
            .ok_or(tr(
                "Git 返回了不完整的远端分支记录",
                "Git returned an incomplete remote branch record",
            ))?;
        if !symref.is_empty() || name.is_empty() {
            continue;
        }
        let Some(remote_tail) = name.strip_prefix(REMOTES) else {
            continue;
        };
        let short = String::from_utf8_lossy(remote_tail).into_owned();
        if let Some((_, branch_name)) = split_remote_branch(&short, &remotes)
            && !branch_name.is_empty()
            && branch_name != "HEAD"
        {
            branches.push(short);
        }
    }
    Ok(branches)
}

/// 读取已配置的远端名称列表，按字节长度降序排列以支持含 `/` 远端名的最长前缀匹配。
fn configured_remotes(state: &WorktreeState) -> Vec<String> {
    let Ok(raw) = checked(
        state.command().arg("remote"),
        tr("无法读取远端列表", "Could not read the remote list"),
    ) else {
        return Vec::new();
    };
    let mut remotes: Vec<String> = String::from_utf8_lossy(&raw)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    remotes.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    remotes.dedup();
    remotes
}

fn split_remote_branch<'a>(full_short: &'a str, remotes: &[String]) -> Option<(&'a str, &'a str)> {
    for remote in remotes {
        if let Some(rest) = full_short.strip_prefix(remote.as_str())
            && let Some(branch) = rest.strip_prefix('/')
        {
            return Some((&full_short[..remote.len()], branch));
        }
    }
    full_short.split_once('/')
}

/// Set or unset the upstream tracking branch for a local branch.
pub fn set_branch_upstream(
    snapshot: &BranchSnapshot,
    reference: &OsStr,
    upstream: Option<&str>,
) -> Result<(), String> {
    let branch = snapshot
        .branches
        .iter()
        .find(|branch| branch.reference == reference)
        .ok_or(tr(
            "请选择列表中的本地分支",
            "Choose a local branch from the list",
        ))?;
    let state = &snapshot.state;
    state.verify()?;
    if exact_ref_oid(state, reference)? != branch.oid {
        return Err(stale().into());
    }
    let output = match upstream.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target_upstream) => run(state
            .command()
            .args([
                "branch",
                &format!("--set-upstream-to={target_upstream}"),
                "--",
            ])
            .arg(&branch.name))?,
        None => run(state
            .command()
            .args(["branch", "--unset-upstream", "--"])
            .arg(&branch.name))?,
    };
    if !output.status.success() {
        return Err(operation_failure(
            if upstream.is_some() {
                tr("无法设置上游分支", "Could not set the upstream branch")
            } else {
                tr("无法解除上游分支", "Could not unset the upstream branch")
            },
            &output,
        ));
    }
    Ok(())
}

/// Checkout a remote-tracking branch as a new local tracking branch.
pub fn checkout_remote_branch(
    snapshot: &BranchSnapshot,
    remote_ref: &OsStr,
    local_name: &str,
) -> Result<(), String> {
    let remote = snapshot
        .remote_branches
        .iter()
        .find(|branch| branch.reference == remote_ref)
        .ok_or(tr(
            "请选择列表中的远端分支",
            "Choose a remote branch from the list",
        ))?;
    let local_name = local_name.trim();
    if local_name.is_empty() || local_name == "@" || local_name == "-" {
        return Err(tr("请输入有效的本地分支名", "Enter a valid local branch name").into());
    }
    let state = &snapshot.state;
    state.verify()?;
    if exact_ref_oid(state, remote_ref)? != remote.oid {
        return Err(stale().into());
    }
    let checked_name = checked(
        state
            .command()
            .args(["check-ref-format", "--branch", local_name]),
        tr("无效的分支名", "Invalid branch name"),
    )?;
    if line_content(&checked_name)? != local_name.as_bytes() {
        return Err(tr("请输入有效的本地分支名", "Enter a valid local branch name").into());
    }
    let local_ref = OsString::from(format!("refs/heads/{local_name}"));
    if ref_exists(&state.target.root, &local_ref)? {
        return Err(if is_zh() {
            format!("本地分支 {local_name} 已存在")
        } else {
            format!("Local branch {local_name} already exists")
        });
    }
    let mut command = state.command();
    let output = run(switch_command(&mut command)
        .args(["--track", "--create", local_name, "--"])
        .arg(remote_ref))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法检出远端分支", "Could not check out the remote branch"),
            &output,
        ));
    }
    Ok(())
}

/// Delete a branch on a remote repository (`git push <remote> --delete <branch>`).
pub fn delete_remote_branch(
    target: &WorktreeTarget,
    remote: &str,
    branch: &str,
) -> Result<(), String> {
    let remote = remote.trim();
    let branch = branch.trim();
    if remote.is_empty() || branch.is_empty() {
        return Err(tr(
            "远端名称与分支名称不能为空",
            "Remote name and branch name cannot be empty",
        )
        .into());
    }
    let state = WorktreeState::read(target)?;
    let output = run(state.command().args([
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=30",
        "push",
        "--",
        remote,
        &format!(":refs/heads/{branch}"),
    ]))?;
    if !output.status.success() {
        return Err(crate::git::redact_urls_in_text(&operation_failure(
            tr("无法删除远端分支", "Could not delete the remote branch"),
            &output,
        )));
    }
    Ok(())
}

fn switch_command(command: &mut Command) -> &mut Command {
    command.args([
        "switch",
        "--no-guess",
        "--no-overwrite-ignore",
        "--no-recurse-submodules",
    ])
}

fn exact_ref_oid(state: &WorktreeState, reference: &OsStr) -> Result<String, String> {
    let output = checked(
        state
            .command()
            .args(["show-ref", "--verify", "--hash", "--"])
            .arg(reference),
        tr("无法读取所选引用", "Could not read the selected ref"),
    )?;
    object_id(line_content(&output)?)
}

fn optional_os(bytes: &[u8]) -> Result<Option<OsString>, String> {
    (!bytes.is_empty()).then(|| os_string(bytes)).transpose()
}

/// 解析 `git for-each-ref` 中 `%(upstream:track,nobracket)`（`LC_ALL=C`）的输出，返回 `(ahead, behind, upstream_gone)`。
fn parse_upstream_track(raw: &[u8]) -> (usize, usize, bool) {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return (0, 0, false);
    }
    if trimmed == "gone" {
        return (0, 0, true);
    }
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut gone = false;
    for part in trimmed.split(',').map(str::trim) {
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.trim().parse::<usize>().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.trim().parse::<usize>().unwrap_or(0);
        } else if part == "gone" {
            gone = true;
        }
    }
    (ahead, behind, gone)
}

fn operation_failure(task: &str, output: &Output) -> String {
    let error = failure(task, output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stdout = stdout.trim();
    if stdout.is_empty() {
        error
    } else {
        format!("{error}\n{stdout}")
    }
}

#[cfg(test)]
mod tests {
    use super::parse_upstream_track;

    #[test]
    fn parses_upstream_track_variants() {
        assert_eq!(parse_upstream_track(b""), (0, 0, false));
        assert_eq!(parse_upstream_track(b"   "), (0, 0, false));
        assert_eq!(parse_upstream_track(b"ahead 3"), (3, 0, false));
        assert_eq!(parse_upstream_track(b"behind 6"), (0, 6, false));
        assert_eq!(parse_upstream_track(b"ahead 2, behind 5"), (2, 5, false));
        assert_eq!(parse_upstream_track(b"gone"), (0, 0, true));
        assert_eq!(parse_upstream_track(b"ahead abc, unknown"), (0, 0, false));
    }
}
