//! Standard and interactive Git rebase preview, execution, and Continue/Skip/Abort recovery.

use std::{
    collections::{BTreeSet, HashSet},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::{
    git::{
        self, WorktreeIdentity, checked, failure, is_oid, line_content, object_id, os_string, run,
        worktree_identity,
    },
    history::Commit,
    i18n::{is_zh, tr},
    staging::ChangesHead,
    worktree::WorktreeTarget,
};

fn stale_worktree() -> &'static str {
    tr(
        "工作树、当前分支或 HEAD 已变更，请重新核对操作",
        "The worktree, current branch or HEAD changed. Check the operation and try again.",
    )
}

fn stale_rebase() -> &'static str {
    tr(
        "进行中的 Rebase 状态已变化，请刷新后重试",
        "The Rebase in progress changed. Refresh and try again.",
    )
}
const MSG_DIR_NAME: &str = "githalo-rebase-msgs";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebaseStatus {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    head_name: String,
    onto_oid: String,
    stopped_oid: Option<String>,
    stopped_subject: String,
    current_step: Option<usize>,
    total_steps: Option<usize>,
    interactive: bool,
    conflicts: Vec<PathBuf>,
}

impl RebaseStatus {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn head_name(&self) -> &str {
        &self.head_name
    }

    pub fn onto_oid(&self) -> &str {
        &self.onto_oid
    }

    pub fn stopped_oid(&self) -> Option<&str> {
        self.stopped_oid.as_deref()
    }

    pub fn stopped_subject(&self) -> &str {
        &self.stopped_subject
    }

    pub fn progress(&self) -> Option<(usize, usize)> {
        Some((self.current_step?, self.total_steps?))
    }

    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    pub fn conflicts(&self) -> &[PathBuf] {
        &self.conflicts
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebasePreview {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    onto_ref: OsString,
    onto_display: String,
    onto_oid: String,
    commits: Vec<Commit>,
}

impl RebasePreview {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn onto_ref(&self) -> &OsStr {
        &self.onto_ref
    }

    pub fn onto_display(&self) -> &str {
        &self.onto_display
    }

    pub fn onto_oid(&self) -> &str {
        &self.onto_oid
    }

    pub fn commits(&self) -> &[Commit] {
        &self.commits
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InteractiveRebasePreview {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    /// `None` means `--root` (includes the root commit).
    base_oid: Option<String>,
    commits: Vec<Commit>,
}

impl InteractiveRebasePreview {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn base_oid(&self) -> Option<&str> {
        self.base_oid.as_deref()
    }

    pub fn commits(&self) -> &[Commit] {
        &self.commits
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseTodoAction {
    Pick,
    Reword(String),
    Fixup,
    Squash(Option<String>),
    Drop,
}

impl RebaseTodoAction {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Pick => "Pick",
            Self::Reword(_) => "Reword",
            Self::Fixup => "Fixup",
            Self::Squash(_) => "Squash",
            Self::Drop => "Drop",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RebaseTodoItem {
    pub oid: String,
    pub action: RebaseTodoAction,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseOutcome {
    Completed {
        new_head_oid: String,
    },
    Stopped {
        status: Box<RebaseStatus>,
        details: String,
    },
    AutostashConflict {
        new_head_oid: String,
        details: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RebaseAbortOutcome {
    Aborted { head_oid: String },
}

/// Inspect whether the worktree currently has an in-progress rebase (`rebase-merge` or `rebase-apply`).
pub fn read_state(target: &WorktreeTarget) -> Result<Option<RebaseStatus>, String> {
    let checkout = Checkout::read(target)?;
    let Some((dir, is_merge_backend)) = checkout.rebase_dir() else {
        return Ok(None);
    };
    let head = checkout.head()?;
    let head_name = read_trimmed(&dir.join("head-name"))
        .map(|s| s.strip_prefix("refs/heads/").unwrap_or(&s).to_owned())
        .unwrap_or_else(|| "HEAD".to_owned());
    let onto_oid = read_trimmed(&dir.join("onto")).unwrap_or_default();
    let stopped_oid = read_trimmed(&dir.join("stopped-sha"))
        .filter(|s| is_oid(s.as_bytes()))
        .or_else(|| checkout.pseudo_ref_oid("REBASE_HEAD").ok().flatten());
    let stopped_subject = stopped_oid
        .as_deref()
        .and_then(|oid| checkout.commit_subject(oid).ok())
        .unwrap_or_default();
    let (current_step, total_steps) = if is_merge_backend {
        (
            read_usize(&dir.join("msgnum")),
            read_usize(&dir.join("end")),
        )
    } else {
        (read_usize(&dir.join("next")), read_usize(&dir.join("last")))
    };
    let interactive = dir.join("interactive").exists();
    let conflicts = checkout.unmerged_paths()?;
    Ok(Some(RebaseStatus {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        head_name,
        onto_oid,
        stopped_oid,
        stopped_subject,
        current_step,
        total_steps,
        interactive,
        conflicts,
    }))
}

/// Preview rebasing the current checkout onto `onto_ref`.
pub fn preview_rebase(target: &WorktreeTarget, onto_ref: &OsStr) -> Result<RebasePreview, String> {
    let checkout = Checkout::read(target)?;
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
                "The worktree still has unresolved conflict files ({}). Resolve them first",
                join_paths(&conflicts)
            )
        });
    }
    let head = checkout.head()?;
    let head_oid = head.oid.as_deref().ok_or(tr(
        "当前分支尚无提交，无法执行 Rebase",
        "The current branch has no commits, so Rebase is not possible",
    ))?;
    if head.branch_ref.as_deref() == Some(onto_ref) {
        return Err(tr(
            "不能将当前分支 Rebase 到自身",
            "A branch cannot be rebased onto itself",
        )
        .into());
    }
    let onto_oid = exact_ref_oid(&checkout, onto_ref)?;
    let commits = checkout.commits_between(Some(&onto_oid), head_oid)?;
    checkout.verify_head(&head)?;
    let raw = onto_ref.to_string_lossy();
    let onto_display = raw
        .strip_prefix("refs/heads/")
        .or_else(|| raw.strip_prefix("refs/remotes/"))
        .unwrap_or(&raw)
        .to_owned();
    Ok(RebasePreview {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        onto_ref: onto_ref.to_os_string(),
        onto_display,
        onto_oid,
        commits,
    })
}

/// Execute a previously previewed standard rebase onto `preview.onto_oid`.
pub fn execute_rebase(preview: &RebasePreview, autostash: bool) -> Result<RebaseOutcome, String> {
    let checkout = Checkout::read(&preview.worktree)?;
    if checkout.identity != preview.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&preview.head)?;
    checkout.ensure_idle()?;
    if exact_ref_oid(&checkout, &preview.onto_ref)? != preview.onto_oid {
        return Err(tr(
            "目标基底分支已指向新的提交，请重新预览后执行 Rebase",
            "The target base branch now points to a new commit. Preview again and then run Rebase",
        )
        .into());
    }

    let mut cmd = checkout.write_command();
    cmd.arg("rebase");
    if autostash {
        cmd.arg("--autostash");
    }
    cmd.arg(&preview.onto_oid);
    let output = run(&mut cmd)?;
    finish_rebase_command(
        &checkout,
        &preview.worktree,
        output,
        tr("无法执行 Rebase", "Could not run Rebase"),
    )
}

/// Checkout a local branch and rebase it onto `onto_ref` (`git rebase [--autostash] <onto_oid> <branch>`).
pub fn checkout_and_rebase(
    target: &WorktreeTarget,
    branch_ref: &OsStr,
    onto_ref: &OsStr,
    autostash: bool,
) -> Result<RebaseOutcome, String> {
    let checkout = Checkout::read(target)?;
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
                "The worktree still has unresolved conflict files ({}). Resolve them first",
                join_paths(&conflicts)
            )
        });
    }
    let Some(branch_name_bytes) = branch_ref.as_encoded_bytes().strip_prefix(b"refs/heads/") else {
        return Err(tr(
            "仅支持检出本地分支并执行 Rebase",
            "Only local branches can be checked out and rebased",
        )
        .into());
    };
    if branch_name_bytes.is_empty()
        || branch_name_bytes.starts_with(b"-")
        || branch_name_bytes == b"@"
    {
        return Err(tr("无效的本地分支名", "Invalid local branch name").into());
    }
    let branch_name = os_string(branch_name_bytes)?;
    if branch_ref == onto_ref {
        return Err(tr(
            "不能将分支 Rebase 到自身",
            "A branch cannot be rebased onto itself",
        )
        .into());
    }
    let _branch_oid = exact_ref_oid(&checkout, branch_ref)?;
    let onto_oid = exact_ref_oid(&checkout, onto_ref)?;

    let mut cmd = checkout.write_command();
    cmd.arg("rebase");
    if autostash {
        cmd.arg("--autostash");
    }
    cmd.arg(&onto_oid).arg(&branch_name);
    let output = run(&mut cmd)?;
    finish_rebase_command(
        &checkout,
        target,
        output,
        tr(
            "无法检出并执行 Rebase",
            "Could not check out and run Rebase",
        ),
    )
}

/// Preview an interactive rebase starting from `from_commit_oid` (inclusive of `from_commit_oid` up to `HEAD`).
pub fn preview_interactive(
    target: &WorktreeTarget,
    from_commit_oid: &str,
) -> Result<InteractiveRebasePreview, String> {
    if !is_oid(from_commit_oid.as_bytes()) {
        return Err(tr("无效的起始提交 ID", "Invalid starting commit ID").into());
    }
    let checkout = Checkout::read(target)?;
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
                "The worktree still has unresolved conflict files ({}). Resolve them first",
                join_paths(&conflicts)
            )
        });
    }
    let head = checkout.head()?;
    let head_oid = head.oid.as_deref().ok_or(tr(
        "当前分支尚无提交，无法执行交互式 Rebase",
        "The current branch has no commits, so interactive Rebase is not possible",
    ))?;
    if !checkout.is_ancestor(from_commit_oid, head_oid)? {
        return Err(tr("所选提交不是当前 HEAD 的祖先提交，无法从此提交开始交互式 Rebase", "The selected commit is not an ancestor of HEAD, so interactive Rebase cannot start from it").into());
    }
    let start_commit = checkout.commit_metadata(from_commit_oid)?;
    let base_oid = start_commit.parents.first().cloned();
    let commits = checkout.commits_between(base_oid.as_deref(), head_oid)?;
    if commits.is_empty() {
        return Err(tr(
            "没有可改写的提交范围",
            "There is no range of commits to rewrite",
        )
        .into());
    }
    checkout.verify_head(&head)?;
    Ok(InteractiveRebasePreview {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        base_oid,
        commits,
    })
}

/// Execute an interactive rebase according to `items` (ordered oldest-to-newest).
pub fn execute_interactive(
    preview: &InteractiveRebasePreview,
    items: &[RebaseTodoItem],
    autostash: bool,
) -> Result<RebaseOutcome, String> {
    let checkout = Checkout::read(&preview.worktree)?;
    if checkout.identity != preview.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&preview.head)?;
    checkout.ensure_idle()?;
    if items.is_empty() {
        return Err(tr(
            "交互式 Rebase 清单为空",
            "The interactive Rebase list is empty",
        )
        .into());
    }

    let expected: HashSet<&str> = preview.commits.iter().map(|c| c.oid.as_str()).collect();
    let mut seen = HashSet::new();
    let mut has_prior_commit = false;
    for item in items {
        if !expected.contains(item.oid.as_str()) {
            return Err(tr(
                "提交清单包含不属于本次 Rebase 范围的提交",
                "The commit list has commits that are not part of this Rebase",
            )
            .into());
        }
        if !seen.insert(item.oid.as_str()) {
            return Err(tr(
                "提交清单中存在重复提交",
                "The commit list has duplicate commits",
            )
            .into());
        }
        match &item.action {
            RebaseTodoAction::Pick => has_prior_commit = true,
            RebaseTodoAction::Reword(msg) => {
                if msg.trim().is_empty() || msg.contains('\0') {
                    return Err(tr(
                        "Reword 操作需要填写有效的提交说明",
                        "Reword needs a valid commit message",
                    )
                    .into());
                }
                has_prior_commit = true;
            }
            RebaseTodoAction::Fixup => {
                if !has_prior_commit {
                    return Err(tr(
                        "第一条保留的提交不能设为 Fixup，请保留其前置提交",
                        "The first kept commit cannot be set to Fixup. Keep the commit before it",
                    )
                    .into());
                }
            }
            RebaseTodoAction::Squash(msg) => {
                if !has_prior_commit {
                    return Err(tr(
                        "第一条保留的提交不能设为 Squash，请保留其前置提交",
                        "The first kept commit cannot be set to Squash. Keep the commit before it",
                    )
                    .into());
                }
                if let Some(m) = msg
                    && (m.trim().is_empty() || m.contains('\0'))
                {
                    return Err(tr(
                        "Squash 自定义提交说明不能为空",
                        "The custom Squash commit message cannot be empty",
                    )
                    .into());
                }
            }
            RebaseTodoAction::Drop => {}
        }
    }

    // Store message files, custom GIT_EDITOR helper, and todo script under git_dir so multi-step
    // conflict pauses survive app restarts and Skip never corrupts the preceding commit's message.
    let msg_dir = checkout.identity.git_dir.join(MSG_DIR_NAME);
    let _ = fs::remove_dir_all(&msg_dir);
    let by_oid_dir = msg_dir.join("by-oid");
    fs::create_dir_all(&by_oid_dir).map_err(|e| {
        if is_zh() {
            format!("无法准备 Rebase 临时目录（{e}）")
        } else {
            format!("Could not prepare the temporary Rebase folder ({e})")
        }
    })?;

    let mut todo = String::new();
    let mut needs_custom_editor = false;
    for item in items {
        match &item.action {
            RebaseTodoAction::Pick => {
                todo.push_str(&format!("pick {}\n", item.oid));
            }
            RebaseTodoAction::Reword(msg) => {
                let file = by_oid_dir.join(format!("{}.txt", item.oid));
                fs::write(&file, msg).map_err(|e| {
                    if is_zh() {
                        format!("无法写入提交说明文件（{e}）")
                    } else {
                        format!("Could not write the commit message file ({e})")
                    }
                })?;
                needs_custom_editor = true;
                todo.push_str(&format!("reword {}\n", item.oid));
            }
            RebaseTodoAction::Fixup => {
                todo.push_str(&format!("fixup {}\n", item.oid));
            }
            RebaseTodoAction::Squash(Some(msg)) => {
                let file = by_oid_dir.join(format!("{}.txt", item.oid));
                fs::write(&file, msg).map_err(|e| {
                    if is_zh() {
                        format!("无法写入提交说明文件（{e}）")
                    } else {
                        format!("Could not write the commit message file ({e})")
                    }
                })?;
                needs_custom_editor = true;
                todo.push_str(&format!("squash {}\n", item.oid));
            }
            RebaseTodoAction::Squash(None) => {
                todo.push_str(&format!("squash {}\n", item.oid));
            }
            RebaseTodoAction::Drop => {
                todo.push_str(&format!("drop {}\n", item.oid));
            }
        }
    }
    if needs_custom_editor {
        write_rebase_editor_script(&msg_dir)?;
    }
    let todo_file = msg_dir.join("todo.txt");
    fs::write(&todo_file, &todo).map_err(|e| {
        if is_zh() {
            format!("无法写入 Rebase 计划文件（{e}）")
        } else {
            format!("Could not write the Rebase plan file ({e})")
        }
    })?;
    let seq_editor = format!("cp {} ", shell_quote(&checkout.worktree.root, &todo_file));

    let mut cmd = checkout.write_command();
    attach_rebase_editor(&checkout, &mut cmd);
    cmd.env("GIT_SEQUENCE_EDITOR", seq_editor)
        .args(["rebase", "-i"]);
    if autostash {
        cmd.arg("--autostash");
    }
    match &preview.base_oid {
        Some(base) => {
            cmd.arg(base);
        }
        None => {
            cmd.arg("--root");
        }
    }
    let output = run(&mut cmd)?;
    finish_rebase_command(
        &checkout,
        &preview.worktree,
        output,
        tr("无法执行交互式 Rebase", "Could not run interactive Rebase"),
    )
}

/// Stage a resolved conflicted path during an in-progress rebase.
pub fn mark_resolved(status: &RebaseStatus, path: &Path) -> Result<(), String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_status(&checkout, status)?;
    let conflicts = checkout.unmerged_paths()?;
    if !conflicts.iter().any(|entry| entry == path) {
        return Err(tr(
            "所选文件已不在冲突列表中，请刷新状态",
            "The selected file is no longer in the conflict list. Refresh and try again",
        )
        .into());
    }
    let full = status.worktree.root.join(path);
    match fs::symlink_metadata(&full) {
        Ok(meta) => {
            if meta.is_file() && has_conflict_markers(&full)? {
                return Err(if is_zh() {
                    format!(
                        "{} 仍包含冲突标记（<<<<<<< / >>>>>>>），请先编辑解决并保存",
                        path.display()
                    )
                } else {
                    format!(
                        "{} still has conflict markers (<<<<<<< / >>>>>>>). Edit it to resolve them and save",
                        path.display()
                    )
                });
            }
            checked(
                checkout.write_command().args(["add", "--"]).arg(path),
                tr(
                    "无法将已解决的文件加入暂存区",
                    "Could not stage the resolved file",
                ),
            )?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            checked(
                checkout
                    .write_command()
                    .args(["rm", "--quiet", "--"])
                    .arg(path),
                tr(
                    "无法记录已删除的冲突文件",
                    "Could not record the deleted conflict file",
                ),
            )?;
        }
        Err(error) => {
            return Err(if is_zh() {
                format!("无法读取冲突文件 {}（{error}）", path.display())
            } else {
                format!(
                    "Could not read the conflict file {} ({error})",
                    path.display()
                )
            });
        }
    }
    Ok(())
}

/// Continue an in-progress rebase after conflicts are resolved and staged.
pub fn continue_rebase(status: &RebaseStatus) -> Result<RebaseOutcome, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_status(&checkout, status)?;
    let conflicts = checkout.unmerged_paths()?;
    if !conflicts.is_empty() {
        return Err(if is_zh() {
            format!(
                "仍有未解决的冲突文件（{}），请先解决并暂存后再继续",
                join_paths(&conflicts)
            )
        } else {
            format!(
                "There are still unresolved conflict files ({}). Resolve and stage them, then continue",
                join_paths(&conflicts)
            )
        });
    }
    let mut cmd = checkout.write_command();
    attach_rebase_editor(&checkout, &mut cmd);
    let output = run(cmd.args(["rebase", "--continue"]))?;
    finish_rebase_command(
        &checkout,
        &status.worktree,
        output,
        tr("无法继续 Rebase", "Could not continue Rebase"),
    )
}

/// Skip the current conflicting/empty commit in an in-progress rebase.
pub fn skip_rebase(status: &RebaseStatus) -> Result<RebaseOutcome, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_status(&checkout, status)?;
    let mut cmd = checkout.write_command();
    attach_rebase_editor(&checkout, &mut cmd);
    let output = run(cmd.args(["rebase", "--skip"]))?;
    finish_rebase_command(
        &checkout,
        &status.worktree,
        output,
        tr(
            "无法跳过当前 Rebase 提交",
            "Could not skip the current Rebase commit",
        ),
    )
}

/// Abort an in-progress rebase and restore original branch, HEAD, index, and worktree.
pub fn abort_rebase(status: &RebaseStatus) -> Result<RebaseAbortOutcome, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_status(&checkout, status)?;
    let output = run(checkout.write_command().args(["rebase", "--abort"]))?;
    let _ = fs::remove_dir_all(checkout.identity.git_dir.join(MSG_DIR_NAME));
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法中止 Rebase", "Could not abort Rebase"),
            &output,
        ));
    }
    if checkout.rebase_dir().is_some() {
        return Err(tr(
            "中止 Rebase 后仍检测到进行中状态，请检查工作树",
            "A Rebase still seems to be in progress after aborting. Check the worktree",
        )
        .into());
    }
    let head = checkout.head()?;
    let head_oid = head.oid.ok_or(tr(
        "中止 Rebase 后无法读取当前 HEAD",
        "Could not read HEAD after aborting Rebase",
    ))?;
    Ok(RebaseAbortOutcome::Aborted { head_oid })
}

fn finish_rebase_command(
    checkout: &Checkout,
    target: &WorktreeTarget,
    output: Output,
    task: &str,
) -> Result<RebaseOutcome, String> {
    if let Some(status) = read_state(target)? {
        return Ok(RebaseOutcome::Stopped {
            status: Box::new(status),
            details: command_details(&output),
        });
    }
    let _ = fs::remove_dir_all(checkout.identity.git_dir.join(MSG_DIR_NAME));
    let has_unmerged = !checkout.unmerged_paths()?.is_empty();
    if has_unmerged || is_autostash_conflict_output(&output, has_unmerged) {
        let new_head_oid = checkout.head()?.oid.unwrap_or_default();
        return Ok(RebaseOutcome::AutostashConflict {
            new_head_oid,
            details: command_details(&output),
        });
    }
    if output.status.success() {
        let head = checkout.head()?;
        let new_head_oid = head.oid.ok_or(tr(
            "Rebase 完成后无法读取当前 HEAD",
            "Could not read HEAD after Rebase finished",
        ))?;
        return Ok(RebaseOutcome::Completed { new_head_oid });
    }
    Err(operation_failure(task, &output))
}

pub(crate) fn is_autostash_conflict_output(output: &Output, has_unmerged: bool) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    stderr.contains("Applying autostash resulted in conflicts")
        || stdout.contains("Applying autostash resulted in conflicts")
        || (has_unmerged && (stderr.contains("autostash") || stdout.contains("autostash")))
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

    fn rebase_dir(&self) -> Option<(PathBuf, bool)> {
        let merge_dir = self.identity.git_dir.join("rebase-merge");
        if merge_dir.is_dir() {
            return Some((merge_dir, true));
        }
        let apply_dir = self.identity.git_dir.join("rebase-apply");
        if apply_dir.is_dir() {
            return Some((apply_dir, false));
        }
        None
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
            return Err(stale_worktree().into());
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
        if self.rebase_dir().is_some() {
            return Err(tr("当前工作树已有进行中的 Rebase，请先继续、跳过或中止", "A Rebase is already in progress in this worktree. Continue, skip or abort it first").into());
        }
        for pseudo in ["CHERRY_PICK_HEAD", "MERGE_HEAD", "REVERT_HEAD"] {
            if self.pseudo_ref_oid(pseudo)?.is_some() {
                return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into());
            }
        }
        if self.identity.git_dir.join("sequencer").exists() {
            return Err(tr(
                "当前工作树已有进行中的 Git 操作，请先完成或中止",
                "A Git operation is already in progress in this worktree. Finish or abort it first",
            )
            .into());
        }
        Ok(())
    }

    fn unmerged_paths(&self) -> Result<Vec<PathBuf>, String> {
        let output = checked(
            self.command().args(["ls-files", "--unmerged", "-z", "--"]),
            tr(
                "无法检查工作树冲突",
                "Could not check for worktree conflicts",
            ),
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

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, String> {
        let output =
            run(self
                .command()
                .args(["merge-base", "--is-ancestor", ancestor, descendant]))?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failure(
                tr(
                    "无法检查提交祖先关系",
                    "Could not check the commit ancestry",
                ),
                &output,
            )),
        }
    }

    fn commit_subject(&self, oid: &str) -> Result<String, String> {
        let data = checked(
            self.command()
                .args(["log", "-1", "--no-show-signature", "--format=%s", oid, "--"]),
            tr("无法读取提交说明", "Could not read the commit message"),
        )?;
        Ok(String::from_utf8_lossy(&data).trim().to_owned())
    }

    fn commit_metadata(&self, oid: &str) -> Result<Commit, String> {
        let data = checked(
            self.command().args([
                "log",
                "-1",
                "--no-show-signature",
                "--no-color",
                "-z",
                crate::history::COMMIT_LOG_FORMAT,
                oid,
                "--",
            ]),
            tr("无法读取提交详情", "Could not read the commit"),
        )?;
        let stripped = data.strip_suffix(b"\0").unwrap_or(&data);
        let mut parts = stripped.split(|&b| b == 0);
        let resolved_oid = object_id(parts.next().ok_or_else(|| {
            tr(
                "Git 返回了不完整的提交详情",
                "Git returned incomplete commit details",
            )
            .to_owned()
        })?)?;
        let mut next = || {
            parts
                .next()
                .map(|v| String::from_utf8_lossy(v).into_owned())
                .ok_or_else(|| {
                    tr(
                        "Git 返回了不完整的提交详情",
                        "Git returned incomplete commit details",
                    )
                    .to_owned()
                })
        };
        Ok(Commit {
            oid: resolved_oid,
            parents: next()?.split_whitespace().map(String::from).collect(),
            author: next()?,
            date: next()?,
            timestamp: next()?.trim().parse::<i64>().ok(),
            subject: next()?,
            refs: Vec::new(),
        })
    }

    fn commits_between(
        &self,
        base_oid: Option<&str>,
        head_oid: &str,
    ) -> Result<Vec<Commit>, String> {
        let mut cmd = self.command();
        cmd.args([
            "log",
            "--reverse",
            "--no-merges",
            "--no-show-signature",
            "--no-color",
            "-z",
            crate::history::COMMIT_LOG_FORMAT,
        ]);
        match base_oid {
            Some(base) => {
                cmd.arg(format!("{base}..{head_oid}"));
            }
            None => {
                cmd.arg(head_oid);
            }
        }
        let data = checked(
            cmd.arg("--"),
            tr(
                "无法读取 Rebase 提交列表",
                "Could not read the Rebase commit list",
            ),
        )?;
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let stripped = data.strip_suffix(b"\0").unwrap_or(&data);
        let mut iter = stripped.split(|&b| b == 0);
        let mut commits = Vec::new();
        while let Some(raw_oid) = iter.next() {
            let oid = object_id(raw_oid)?;
            let mut next = || {
                iter.next()
                    .map(|v| String::from_utf8_lossy(v).into_owned())
                    .ok_or_else(|| {
                        tr(
                            "Git 返回了不完整的提交列表",
                            "Git returned an incomplete commit list",
                        )
                        .to_owned()
                    })
            };
            commits.push(Commit {
                oid,
                parents: next()?.split_whitespace().map(String::from).collect(),
                author: next()?,
                date: next()?,
                timestamp: next()?.trim().parse::<i64>().ok(),
                subject: next()?,
                refs: Vec::new(),
            });
        }
        Ok(commits)
    }
}

fn exact_ref_oid(checkout: &Checkout, reference: &OsStr) -> Result<String, String> {
    let output = checked(
        checkout
            .command()
            .args(["show-ref", "--verify", "--hash", "--"])
            .arg(reference),
        tr(
            "无法读取所选分支引用",
            "Could not read the selected branch ref",
        ),
    )?;
    object_id(line_content(&output)?)
}

fn verify_status(checkout: &Checkout, status: &RebaseStatus) -> Result<(), String> {
    if checkout.identity != status.identity {
        return Err(stale_worktree().into());
    }
    if checkout.rebase_dir().is_none() {
        return Err(stale_rebase().into());
    }
    checkout.verify_head(&status.head)?;
    Ok(())
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_usize(path: &Path) -> Option<usize> {
    read_trimmed(path)?.parse().ok()
}

fn shell_quote(root: &Path, path: &Path) -> String {
    let git_path = crate::platform::git_path_for(root, path);
    let text = git_path.to_string_lossy();
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn write_rebase_editor_script(msg_dir: &Path) -> Result<(), String> {
    let script_path = msg_dir.join("editor.sh");
    // 原生 reword/squash 编辑器脚本：根据 rebase-merge/done 末尾已执行的命令及 OID 写入自定义提交说明。
    // 若遇冲突被 Skip，Git 不会触发该步骤的编辑器，彻底杜绝篡改前一条提交说明。
    let script = r#"#!/bin/sh
TARGET="$1"
MSG_DIR="$(dirname "$0")"
GIT_DIR="$(dirname "$MSG_DIR")"
DONE_FILE="$GIT_DIR/rebase-merge/done"
if [ -f "$DONE_FILE" ]; then
  MATCH=""
  LINE_NO=$(wc -l < "$DONE_FILE" | tr -d ' ')
  while [ "$LINE_NO" -gt 0 ]; do
    LINE=$(sed -n "${LINE_NO}p" "$DONE_FILE")
    CMD=$(printf '%s\n' "$LINE" | awk '{print $1}')
    OID=$(printf '%s\n' "$LINE" | awk '{print $2}')
    case "$CMD" in
      reword|r|squash|s)
        if [ -n "$OID" ]; then
          if [ -f "$MSG_DIR/by-oid/$OID.txt" ]; then
            MATCH="$MSG_DIR/by-oid/$OID.txt"
            break
          fi
          for cand in "$MSG_DIR/by-oid/${OID}"*.txt; do
            if [ -f "$cand" ]; then
              MATCH="$cand"
              break
            fi
          done
          [ -n "$MATCH" ] && break
        fi
        if [ "$CMD" = "reword" ] || [ "$CMD" = "r" ]; then
          break
        fi
        ;;
      fixup|f)
        ;;
      pick|p)
        break
        ;;
    esac
    LINE_NO=$((LINE_NO - 1))
  done
  if [ -n "$MATCH" ]; then
    cp "$MATCH" "$TARGET"
  fi
fi
exit 0
"#;
    fs::write(&script_path, script).map_err(|e| {
        if is_zh() {
            format!("无法写入 Rebase 编辑器脚本（{e}）")
        } else {
            format!("Could not write the Rebase editor script ({e})")
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o700);
        fs::set_permissions(&script_path, perms).map_err(|e| {
            if is_zh() {
                format!("无法设置 Rebase 编辑器脚本权限（{e}）")
            } else {
                format!("Could not set permissions on the Rebase editor script ({e})")
            }
        })?;
    }
    Ok(())
}

fn attach_rebase_editor(checkout: &Checkout, cmd: &mut Command) {
    let editor = checkout
        .identity
        .git_dir
        .join(MSG_DIR_NAME)
        .join("editor.sh");
    if editor.is_file() {
        // 显式通过 `sh` 启动脚本，兼容 Windows 下向 WSL2 9P 写入脚本默认无 POSIX +x 权限位的场景。
        cmd.env(
            "GIT_EDITOR",
            format!("sh {}", shell_quote(&checkout.worktree.root, &editor)),
        );
    }
}

fn has_conflict_markers(path: &Path) -> Result<bool, String> {
    crate::conflict_ops::has_conflict_markers_file(path)
}

fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(tr("、", ", "))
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

fn operation_failure(task: &str, output: &Output) -> String {
    let details = command_details(output);
    if details.is_empty() {
        if is_zh() {
            format!("{task}（{}）", output.status)
        } else {
            format!("{task} ({})", output.status)
        }
    } else if is_zh() {
        format!("{task}（{details}）")
    } else {
        format!("{task} ({details})")
    }
}
