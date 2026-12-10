//! History write operations: Undo Commit, Reset (Soft/Mixed/Hard/Keep), Revert with recovery, and Tags.

use crate::wsl::GitCommandExt as _;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::{
    git::{
        self, WorktreeIdentity, checked, failure, is_oid, line_content, object_id, os_string,
        ref_exists, run, worktree_identity,
    },
    history::{self, ChangedFile, Commit},
    i18n::{is_zh, tr},
    rebase_ops::{self, RebaseStatus},
    staging::ChangesHead,
    worktree::WorktreeTarget,
};

fn stale_worktree() -> &'static str {
    tr(
        "工作树、当前分支或 HEAD 已变更，请重新核对操作",
        "The worktree, current branch or HEAD changed. Check the operation and try again.",
    )
}

fn stale_revert() -> &'static str {
    tr(
        "进行中的 Revert 状态已变化，请刷新后重试",
        "The Revert in progress changed. Refresh and try again.",
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetMode {
    Soft,
    Mixed,
    Hard,
    Keep,
}

impl ResetMode {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
            Self::Keep => "--keep",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Soft => tr(
                "Soft（保留暂存区和工作区）",
                "Soft (keep staged and working changes)",
            ),
            Self::Mixed => tr(
                "Mixed（重置暂存区，保留工作区）",
                "Mixed (reset staged changes, keep working changes)",
            ),
            Self::Hard => tr(
                "Hard（丢弃暂存区和工作区全部改动）",
                "Hard (discard all staged and working changes)",
            ),
            Self::Keep => tr(
                "Keep（保留无冲突的本地修改）",
                "Keep (keep local changes that do not conflict)",
            ),
        }
    }

    pub fn short_name(self) -> &'static str {
        match self {
            Self::Soft => "Soft",
            Self::Mixed => "Mixed",
            Self::Hard => "Hard",
            Self::Keep => "Keep",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResetPreview {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    target: Commit,
    dirty_files: usize,
}

impl ResetPreview {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn target(&self) -> &Commit {
        &self.target
    }

    pub fn dirty_files(&self) -> usize {
        self.dirty_files
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UndoCommitOutcome {
    pub undone_oid: String,
    pub new_head_oid: String,
    pub undone_subject: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevertStatus {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    revert_head: String,
    commit_subject: String,
    commit_author: String,
    commit_date: String,
    conflicts: Vec<PathBuf>,
    empty_commit: bool,
}

impl RevertStatus {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn revert_head(&self) -> &str {
        &self.revert_head
    }

    pub fn commit_subject(&self) -> &str {
        &self.commit_subject
    }

    pub fn commit_author(&self) -> &str {
        &self.commit_author
    }

    pub fn commit_date(&self) -> &str {
        &self.commit_date
    }

    pub fn conflicts(&self) -> &[PathBuf] {
        &self.conflicts
    }

    pub fn is_empty_commit(&self) -> bool {
        self.empty_commit
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevertPreview {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    commit: Commit,
    files: Vec<ChangedFile>,
}

impl RevertPreview {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn commit(&self) -> &Commit {
        &self.commit
    }

    pub fn files(&self) -> &[ChangedFile] {
        &self.files
    }

    pub fn is_merge_commit(&self) -> bool {
        self.commit.parents.len() > 1
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RevertOptions {
    /// 1-based parent number for reverting merge commits (`-m <n>`).
    pub mainline: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RevertOutcome {
    Reverted {
        new_head_oid: String,
    },
    Stopped {
        status: Box<RevertStatus>,
        details: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RevertAbortOutcome {
    Aborted { head_oid: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TagInfo {
    pub name: String,
    pub oid: String,
    pub annotated: bool,
    pub subject: String,
}

/// Undo the most recent commit on the current branch (`git reset --soft HEAD^`), keeping its changes staged.
pub fn undo_last_commit(
    target: &WorktreeTarget,
    expected_head_oid: &str,
) -> Result<UndoCommitOutcome, String> {
    if !is_oid(expected_head_oid.as_bytes()) {
        return Err(tr("无效的提交 ID", "Invalid commit ID").into());
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let head = checkout.head()?;
    if head.oid.as_deref() != Some(expected_head_oid) {
        return Err(tr(
            "只能撤销当前分支的最新提交（HEAD 已变化）",
            "Only the latest commit of the current branch can be undone (HEAD changed)",
        )
        .into());
    }
    let commit = checkout.commit_metadata(expected_head_oid)?;
    let Some(parent_oid) = commit.parents.first().cloned() else {
        return Err(tr(
            "根提交没有父提交，无法执行 Undo Commit",
            "The root commit has no parent, so Undo Commit is not possible",
        )
        .into());
    };
    checkout.verify_head(&head)?;
    let output = run(checkout
        .write_command()
        .args(["reset", "--soft", &parent_oid]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法撤销最近提交", "Could not undo the latest commit"),
            &output,
        ));
    }
    let new_head = checkout.head()?;
    let new_head_oid = new_head.oid.ok_or(tr(
        "撤销后无法读取当前 HEAD",
        "Could not read HEAD after the undo",
    ))?;
    Ok(UndoCommitOutcome {
        undone_oid: commit.oid,
        new_head_oid,
        undone_subject: commit.subject,
    })
}

/// Build a confirmation preview for resetting the current checkout to `commit_oid`.
pub fn preview_reset(target: &WorktreeTarget, commit_oid: &str) -> Result<ResetPreview, String> {
    if !is_oid(commit_oid.as_bytes()) {
        return Err(tr("无效的目标提交 ID", "Invalid target commit ID").into());
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let head = checkout.head()?;
    if head.oid.is_none() {
        return Err(tr(
            "当前分支尚无提交，无法执行 Reset",
            "The current branch has no commits, so Reset is not possible",
        )
        .into());
    }
    let commit = checkout.commit_metadata(commit_oid)?;
    let dirty_files = checkout.dirty_file_count()?;
    checkout.verify_head(&head)?;
    Ok(ResetPreview {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        target: commit,
        dirty_files,
    })
}

/// Execute a previously previewed reset using `mode`.
pub fn execute_reset(preview: &ResetPreview, mode: ResetMode) -> Result<String, String> {
    let checkout = Checkout::read(&preview.worktree)?;
    if checkout.identity != preview.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&preview.head)?;
    checkout.ensure_idle()?;
    let output = run(checkout
        .write_command()
        .args(["reset", mode.flag(), &preview.target.oid]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法执行 Reset", "Could not run Reset"),
            &output,
        ));
    }
    let head = checkout.head()?;
    head.oid.ok_or_else(|| {
        tr(
            "Reset 后无法读取当前 HEAD",
            "Could not read HEAD after Reset",
        )
        .into()
    })
}

/// Inspect whether the worktree currently has an in-progress revert (`REVERT_HEAD`).
pub fn read_revert_state(target: &WorktreeTarget) -> Result<Option<RevertStatus>, String> {
    let checkout = Checkout::read(target)?;
    let Some(revert_head) = checkout.pseudo_ref_oid("REVERT_HEAD")? else {
        return Ok(None);
    };
    let head = checkout.head()?;
    let commit = checkout.commit_metadata(&revert_head)?;
    let conflicts = checkout.unmerged_paths()?;
    let empty_commit = conflicts.is_empty() && checkout.is_cached_empty(&head)?;
    checkout.verify_head(&head)?;
    Ok(Some(RevertStatus {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        revert_head,
        commit_subject: commit.subject,
        commit_author: commit.author,
        commit_date: commit.date,
        conflicts,
        empty_commit,
    }))
}

/// Build a confirmation preview for reverting `commit_oid`.
pub fn preview_revert(target: &WorktreeTarget, commit_oid: &str) -> Result<RevertPreview, String> {
    if !is_oid(commit_oid.as_bytes()) {
        return Err(tr("无效的提交 ID", "Invalid commit ID").into());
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
    if head.oid.is_none() {
        return Err(tr(
            "当前分支尚无提交，无法执行 Revert",
            "The current branch has no commits, so Revert is not possible",
        )
        .into());
    }
    let commit = checkout.commit_metadata(commit_oid)?;
    let files = history::changed_files(&target.root, &commit.oid)?;
    checkout.verify_head(&head)?;
    Ok(RevertPreview {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        commit,
        files,
    })
}

/// Execute a previously previewed revert.
pub fn execute_revert(
    preview: &RevertPreview,
    options: &RevertOptions,
) -> Result<RevertOutcome, String> {
    let checkout = Checkout::read(&preview.worktree)?;
    if checkout.identity != preview.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&preview.head)?;
    checkout.ensure_idle()?;
    let existing_conflicts = checkout.unmerged_paths()?;
    if !existing_conflicts.is_empty() {
        return Err(if is_zh() {
            format!(
                "当前工作树仍有未解决的冲突文件（{}），请先处理冲突",
                join_paths(&existing_conflicts)
            )
        } else {
            format!(
                "The worktree still has unresolved conflict files ({}). Resolve them first",
                join_paths(&existing_conflicts)
            )
        });
    }
    let parent_count = preview.commit.parents.len();
    match (parent_count > 1, options.mainline) {
        (true, Some(mainline)) if (1..=parent_count).contains(&mainline) => {}
        (true, _) => {
            return Err(if is_zh() {
                format!(
                    "所选提交为合并提交（共 {parent_count} 个父提交），需要指定有效的主线父提交编号"
                )
            } else {
                format!(
                    "The selected commit is a merge commit ({parent_count} parents). Specify a valid mainline parent number"
                )
            });
        }
        (false, Some(_)) => {
            return Err(tr(
                "普通提交不支持指定主线父提交（-m）",
                "A regular commit does not support a mainline parent (-m)",
            )
            .into());
        }
        (false, None) => {}
    }

    let mut command = checkout.write_command();
    command.args(["revert", "--no-edit"]);
    if let Some(mainline) = options.mainline {
        command.args(["-m", &mainline.to_string()]);
    }
    command.arg(&preview.commit.oid);

    let output = run(&mut command)?;
    if output.status.success() {
        if let Some(status) = read_revert_state(&preview.worktree)? {
            return Ok(RevertOutcome::Stopped {
                status: Box::new(status),
                details: command_details(&output),
            });
        }
        let head = checkout.head()?;
        let new_head_oid = head.oid.ok_or(tr(
            "Revert 后无法读取当前 HEAD",
            "Could not read HEAD after Revert",
        ))?;
        return Ok(RevertOutcome::Reverted { new_head_oid });
    }
    if let Some(status) = read_revert_state(&preview.worktree)? {
        return Ok(RevertOutcome::Stopped {
            status: Box::new(status),
            details: command_details(&output),
        });
    }
    Err(operation_failure(
        tr("无法执行 Revert", "Could not run Revert"),
        &output,
    ))
}

/// Execute a batch revert for multiple commits ordered newest -> oldest.
pub fn execute_revert_batch(
    target: &WorktreeTarget,
    oids_newest_first: &[String],
) -> Result<RevertOutcome, String> {
    if oids_newest_first.is_empty() {
        return Err(tr("请至少选择一条提交", "Select at least one commit").into());
    }
    for oid in oids_newest_first {
        if !is_oid(oid.as_bytes()) {
            return Err(tr("包含无效的提交 ID", "Contains an invalid commit ID").into());
        }
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let existing_conflicts = checkout.unmerged_paths()?;
    if !existing_conflicts.is_empty() {
        return Err(if is_zh() {
            format!(
                "当前工作树仍有未解决的冲突文件（{}），请先处理冲突",
                join_paths(&existing_conflicts)
            )
        } else {
            format!(
                "The worktree still has unresolved conflict files ({}). Resolve them first",
                join_paths(&existing_conflicts)
            )
        });
    }
    let head = checkout.head()?;
    if head.oid.is_none() {
        return Err(tr(
            "当前分支尚无提交，无法执行 Revert",
            "The current branch has no commits, so Revert is not possible",
        )
        .into());
    }
    for oid in oids_newest_first {
        let commit = checkout.commit_metadata(oid)?;
        if commit.parents.len() > 1 {
            let short = oid.get(..8).unwrap_or(oid);
            return Err(if is_zh() {
                format!(
                    "所选提交中包含合并提交 {short}，请单独对该合并提交执行 Revert 并指定主线父提交"
                )
            } else {
                format!(
                    "The selection includes the merge commit {short}. Revert that merge commit on its own and choose a mainline parent"
                )
            });
        }
    }

    let mut command = checkout.write_command();
    command.args(["revert", "--no-edit"]);
    for oid in oids_newest_first {
        command.arg(oid);
    }

    let output = run(&mut command)?;
    if output.status.success() {
        if let Some(status) = read_revert_state(target)? {
            return Ok(RevertOutcome::Stopped {
                status: Box::new(status),
                details: command_details(&output),
            });
        }
        let head = checkout.head()?;
        let new_head_oid = head.oid.ok_or(tr(
            "Revert 后无法读取当前 HEAD",
            "Could not read HEAD after Revert",
        ))?;
        return Ok(RevertOutcome::Reverted { new_head_oid });
    }
    if let Some(status) = read_revert_state(target)? {
        return Ok(RevertOutcome::Stopped {
            status: Box::new(status),
            details: command_details(&output),
        });
    }
    Err(operation_failure(
        tr("无法执行批量 Revert", "Could not run the batch Revert"),
        &output,
    ))
}

/// Stage a resolved conflict path during an in-progress revert.
pub fn mark_revert_resolved(status: &RevertStatus, path: &Path) -> Result<(), String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_revert_status(&checkout, status)?;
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

/// Continue an in-progress revert once all conflicts are resolved and staged.
pub fn continue_revert(status: &RevertStatus) -> Result<RevertOutcome, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_revert_status(&checkout, status)?;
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
    if checkout.is_cached_empty(&status.head)? {
        return Err(tr(
            "解决后暂存区相对 HEAD 没有剩余变更（空提交）。如无需创建提交，请选择「中止 Revert」",
            "After resolving, nothing is left staged compared with HEAD (empty commit). If you do not need a commit, choose \"Abort Revert\"",
        )
        .into());
    }
    let output = run(checkout.write_command().args(["revert", "--continue"]))?;
    if output.status.success() {
        if let Some(next_status) = read_revert_state(&status.worktree)? {
            return Ok(RevertOutcome::Stopped {
                status: Box::new(next_status),
                details: command_details(&output),
            });
        }
        let head = checkout.head()?;
        let new_head_oid = head.oid.ok_or(tr(
            "继续 Revert 后无法读取当前 HEAD",
            "Could not read HEAD after continuing Revert",
        ))?;
        return Ok(RevertOutcome::Reverted { new_head_oid });
    }
    if let Some(next_status) = read_revert_state(&status.worktree)?
        && (!next_status.conflicts.is_empty() || next_status.revert_head != status.revert_head)
    {
        return Ok(RevertOutcome::Stopped {
            status: Box::new(next_status),
            details: command_details(&output),
        });
    }
    Err(operation_failure(
        tr("无法继续 Revert", "Could not continue Revert"),
        &output,
    ))
}

/// Abort an in-progress revert and restore HEAD, index, and worktree.
pub fn abort_revert(status: &RevertStatus) -> Result<RevertAbortOutcome, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_revert_status(&checkout, status)?;
    let output = run(checkout.write_command().args(["revert", "--abort"]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法中止 Revert", "Could not abort Revert"),
            &output,
        ));
    }
    if checkout.pseudo_ref_oid("REVERT_HEAD")?.is_some() {
        return Err(tr(
            "Revert 中止后仍检测到 REVERT_HEAD，请检查工作树",
            "REVERT_HEAD still exists after aborting Revert. Check the worktree",
        )
        .into());
    }
    let head = checkout.head()?;
    let head_oid = head.oid.ok_or(tr(
        "中止 Revert 后无法读取当前 HEAD",
        "Could not read HEAD after aborting Revert",
    ))?;
    Ok(RevertAbortOutcome::Aborted { head_oid })
}

/// List local tags in the repository.
pub fn list_tags(target: &WorktreeTarget) -> Result<Vec<TagInfo>, String> {
    let checkout = Checkout::read(target)?;
    let output = checked(
        checkout.command().args([
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:short)%00%(objecttype)%00%(objectname)%00%(*objectname)%00%(contents:subject)%00",
            "--",
            "refs/tags/",
        ]),
        tr("无法读取标签列表", "Could not read the tag list"),
    )?;
    let mut tags = Vec::new();
    let mut remaining = output.as_slice();
    while !remaining.is_empty() {
        let mut next = || {
            let (field, tail) = git::split_at_byte(remaining, 0).ok_or(tr(
                "Git 返回了不完整的标签记录",
                "Git returned an incomplete tag record",
            ))?;
            remaining = tail;
            Ok::<_, String>(field)
        };
        let name = String::from_utf8_lossy(next()?).into_owned();
        let object_type = next()?;
        let oid = next()?;
        let peeled = next()?;
        let subject = String::from_utf8_lossy(next()?).into_owned();
        remaining = remaining
            .strip_prefix(b"\n")
            .or_else(|| remaining.strip_prefix(b"\r\n"))
            .unwrap_or(remaining);
        let target_oid = if is_oid(peeled) { peeled } else { oid };
        if !is_oid(target_oid) {
            continue;
        }
        tags.push(TagInfo {
            name,
            oid: object_id(target_oid)?,
            annotated: object_type == b"tag",
            subject,
        });
    }
    Ok(tags)
}

/// Create a lightweight or annotated tag on `commit_oid`.
pub fn create_tag(
    target: &WorktreeTarget,
    commit_oid: &str,
    name: &str,
    message: Option<&str>,
) -> Result<TagInfo, String> {
    let name = name.trim();
    if name.is_empty() || name.starts_with('-') {
        return Err(tr("请输入有效的标签名", "Enter a valid tag name").into());
    }
    if !is_oid(commit_oid.as_bytes()) {
        return Err(tr(
            "标签目标需要完整的提交 ID",
            "The tag target needs a full commit ID",
        )
        .into());
    }
    let checkout = Checkout::read(target)?;
    let full_ref = format!("refs/tags/{name}");
    checked(
        checkout.command().args(["check-ref-format", &full_ref]),
        tr("无效的标签名", "Invalid tag name"),
    )?;
    if ref_exists(&target.root, OsStr::new(&full_ref))? {
        return Err(if is_zh() {
            format!("标签 {name} 已存在")
        } else {
            format!("Tag {name} already exists")
        });
    }
    let commit = checkout.commit_metadata(commit_oid)?;
    let trimmed_msg = message.map(str::trim).filter(|m| !m.is_empty());
    let mut cmd = checkout.write_command();
    if let Some(msg) = trimmed_msg {
        cmd.args(["tag", "-a", "-m", msg, "--", name, &commit.oid]);
    } else {
        cmd.args(["tag", "--", name, &commit.oid]);
    }
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法创建标签", "Could not create the tag"),
            &output,
        ));
    }
    Ok(TagInfo {
        name: name.to_owned(),
        oid: commit.oid,
        annotated: trimmed_msg.is_some(),
        subject: trimmed_msg
            .map(|m| m.lines().next().unwrap_or_default().to_owned())
            .unwrap_or(commit.subject),
    })
}

/// Delete a local tag by name.
pub fn delete_tag(target: &WorktreeTarget, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.starts_with('-') {
        return Err(tr("无效的标签名", "Invalid tag name").into());
    }
    let checkout = Checkout::read(target)?;
    let full_ref = format!("refs/tags/{name}");
    if !ref_exists(&target.root, OsStr::new(&full_ref))? {
        return Err(if is_zh() {
            format!("本地标签 {name} 不存在")
        } else {
            format!("Local tag {name} does not exist")
        });
    }
    let output = run(checkout.write_command().args(["tag", "-d", "--", name]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法删除标签", "Could not delete the tag"),
            &output,
        ));
    }
    Ok(())
}

/// Push a single local tag to `remote` using an explicit full refspec.
pub fn push_tag(target: &WorktreeTarget, remote: &str, name: &str) -> Result<(), String> {
    let remote = remote.trim();
    let name = name.trim();
    if remote.is_empty() || name.is_empty() {
        return Err(tr(
            "请指定有效的远端和标签名",
            "Specify a valid remote and tag name",
        )
        .into());
    }
    let checkout = Checkout::read(target)?;
    let full_ref = format!("refs/tags/{name}");
    if !ref_exists(&target.root, OsStr::new(&full_ref))? {
        return Err(if is_zh() {
            format!("本地标签 {name} 不存在")
        } else {
            format!("Local tag {name} does not exist")
        });
    }
    checked(
        checkout.command().args(["remote", "get-url", "--", remote]),
        tr("无法读取目标远端", "Could not read the target remote"),
    )?;
    let refspec = format!("{full_ref}:{full_ref}");
    let output = run(checkout.write_command().args([
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=30",
        "push",
        "--",
        remote,
        &refspec,
    ]))?;
    if !output.status.success() {
        return Err(git::redact_urls_in_text(&operation_failure(
            tr("推送标签失败", "Could not push the tag"),
            &output,
        )));
    }
    Ok(())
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
        for pseudo in ["CHERRY_PICK_HEAD", "MERGE_HEAD", "REVERT_HEAD"] {
            if self.pseudo_ref_oid(pseudo)?.is_some() {
                return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into());
            }
        }
        for marker in ["rebase-merge", "rebase-apply", "sequencer"] {
            match fs::symlink_metadata(self.identity.git_dir.join(marker)) {
                Ok(_) => return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(if is_zh() {
                        format!("无法检查 Git 进行中状态（{error}）")
                    } else {
                        format!("Could not check the Git operation state ({error})")
                    });
                }
            }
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

    fn dirty_file_count(&self) -> Result<usize, String> {
        let output = checked(
            self.command().args([
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=no",
                "--",
            ]),
            tr("无法检查工作区修改", "Could not check working tree changes"),
        )?;
        let mut count = 0usize;
        let mut iter = output.split(|&b| b == 0);
        while let Some(row) = iter.next() {
            if row.is_empty() {
                continue;
            }
            count += 1;
            // `porcelain=v1 -z` 对重命名/复制条目紧随其后输出源路径作为第二条 NUL 记录，须跳过以免重复计数。
            if row.len() >= 3 && matches!(row[0], b'R' | b'C') {
                let _ = iter.next();
            }
        }
        Ok(count)
    }

    fn is_cached_empty(&self, head: &ChangesHead) -> Result<bool, String> {
        let Some(oid) = head.oid.as_deref() else {
            return Ok(false);
        };
        let output = run(self
            .command()
            .args(["diff", "--cached", "--quiet", oid, "--"]))?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(failure(
                tr("无法核对暂存区差异", "Could not check the staged diff"),
                &output,
            )),
        }
    }

    fn commit_metadata(&self, oid: &str) -> Result<Commit, String> {
        if !is_oid(oid.as_bytes()) {
            return Err(tr("无效的提交 ID", "Invalid commit ID").into());
        }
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
            tr("无法读取所选提交详情", "Could not read the selected commit"),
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
        let parents = next()?.split_whitespace().map(String::from).collect();
        let author = next()?;
        let date = next()?;
        let timestamp = next()?.trim().parse::<i64>().ok();
        let subject = next()?;
        Ok(Commit {
            oid: resolved_oid,
            parents,
            subject,
            author,
            date,
            timestamp,
            refs: Vec::new(),
        })
    }
}

fn verify_revert_status(checkout: &Checkout, status: &RevertStatus) -> Result<(), String> {
    if checkout.identity != status.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&status.head)?;
    let current = checkout.pseudo_ref_oid("REVERT_HEAD")?;
    if current.as_deref() != Some(status.revert_head.as_str()) {
        return Err(stale_revert().into());
    }
    Ok(())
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplySelectedChangesOutcome {
    pub had_conflicts: bool,
    pub message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractChangesOutcome {
    pub rewritten_original_oid: String,
    pub extracted_commit_oid: String,
    pub new_head_oid: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DropChangesOutcome {
    Dropped {
        new_head_oid: String,
    },
    RebaseStopped {
        status: Box<RebaseStatus>,
        details: String,
    },
}

fn validate_relative_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err(tr("文件路径不能为空", "The file path cannot be empty").into());
    }
    for component in path.components() {
        let Component::Normal(part) = component else {
            return Err(tr(
                "文件路径必须位于当前工作树内",
                "The file path must be inside the current worktree",
            )
            .into());
        };
        if part == ".git" {
            return Err(tr(
                "不允许操作 .git 内部目录",
                "Changing the inside of .git is not allowed",
            )
            .into());
        }
    }
    Ok(())
}

fn run_piped(cmd: &mut Command, stdin_bytes: &[u8]) -> Result<Output, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.git_spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().expect("piped Git stdin");
    let mut stdout = child.stdout.take().expect("piped Git stdout");
    let mut stderr = child.stderr.take().expect("piped Git stderr");
    let (status, out, err) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            let _ = stdin.write_all(stdin_bytes);
        });
        let err_reader = scope.spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });
        let mut out = Vec::new();
        let read_res = stdout.read_to_end(&mut out);
        let _ = writer.join();
        let err = err_reader.join().unwrap_or_default();
        let status = read_res.and_then(|_| child.wait());
        (status, out, err)
    });
    let status = status.map_err(|e| e.to_string())?;
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}

/// Apply (or reverse-apply) only the selected file changes from `oids` into the working tree
/// without creating a commit, matching Rebased's "Cherry-Pick Selected Changes" (`reverse = false`)
/// and "Revert Selected Changes" (`reverse = true`).
pub fn apply_commit_file_changes(
    target: &WorktreeTarget,
    oids: &[String],
    files: &[ChangedFile],
    reverse: bool,
    explicit_parent: Option<&str>,
) -> Result<ApplySelectedChangesOutcome, String> {
    if oids.is_empty() || files.is_empty() {
        return Err(tr("未选择提交或文件", "No commit or file selected").into());
    }
    for file in files {
        validate_relative_path(&file.path)?;
        if let Some(old) = &file.previous_path {
            validate_relative_path(old)?;
        }
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    // 反向还原多个非连续提交时须按 newest -> oldest 逆序生成补丁，避免后一条提交修改同一行时 `--reverse` 失败。
    let patch = history::build_files_patch_ordered(
        &target.root,
        oids,
        files,
        true,
        explicit_parent,
        reverse,
    )?;
    if patch.trim().is_empty() {
        return Err(tr(
            "所选文件在此次提交中没有可应用的补丁差异",
            "The selected files have no patch changes to apply in this commit",
        )
        .into());
    }

    let mut cmd = checkout.write_command();
    cmd.args(["apply", "--3way"]);
    if reverse {
        cmd.arg("--reverse");
    }
    let output = run_piped(&mut cmd, patch.as_bytes())?;
    if output.status.success() {
        let verb = if reverse {
            tr("反向还原", "Reversed")
        } else {
            tr("拣选应用", "Cherry-picked")
        };
        let label = if files.len() == 1 {
            files[0].path.display().to_string()
        } else {
            if is_zh() {
                format!("{} 个文件", files.len())
            } else {
                format!("{} files", files.len())
            }
        };
        return Ok(ApplySelectedChangesOutcome {
            had_conflicts: false,
            message: if is_zh() {
                format!("已将 {label} 的选定更改{verb}到工作区")
            } else {
                format!("{verb} the selected changes from {label} in the working tree")
            },
        });
    }

    let details = command_details(&output);
    let conflicts = checkout.unmerged_paths().unwrap_or_default();
    if !conflicts.is_empty() || details.contains("with conflicts") {
        let verb = if reverse {
            tr("反向还原", "Reversed")
        } else {
            tr("拣选应用", "Cherry-picked")
        };
        return Ok(ApplySelectedChangesOutcome {
            had_conflicts: true,
            message: {
                let shown = if conflicts.is_empty() {
                    details
                } else {
                    join_paths(&conflicts)
                };
                if is_zh() {
                    format!("已将选定更改{verb}到工作区，但存在冲突，请在 Commit 页解决（{shown}）")
                } else {
                    format!(
                        "{verb} the selected changes in the working tree, but there are conflicts. Resolve them on the Commit page ({shown})"
                    )
                }
            },
        });
    }

    let task = if reverse {
        tr(
            "无法反向还原选定更改到工作区",
            "Could not reverse the selected changes in the working tree",
        )
    } else {
        tr(
            "无法将选定更改拣选到工作区",
            "Could not cherry-pick the selected changes into the working tree",
        )
    };
    Err(operation_failure(task, &output))
}

/// Overwrite the working-tree version of `files` with their content at commit `oid`
/// (or remove the working-tree file if it did not exist at `oid`), matching Rebased's
/// "Get from Revision".
pub fn checkout_files_from_revision(
    target: &WorktreeTarget,
    oid: &str,
    files: &[ChangedFile],
) -> Result<String, String> {
    if !is_oid(oid.as_bytes()) {
        return Err(tr("无效的提交 ID", "Invalid commit ID").into());
    }
    if files.is_empty() {
        return Err(tr("未选择文件", "No file selected").into());
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;

    let mut restored = 0usize;
    let mut removed = 0usize;
    let mut to_restore: Vec<PathBuf> = Vec::new();
    let mut to_remove: Vec<PathBuf> = Vec::new();

    for file in files {
        validate_relative_path(&file.path)?;
        if history::revision_has_file(&target.root, oid, &file.path)? {
            to_restore.push(file.path.clone());
        } else {
            to_remove.push(file.path.clone());
        }
    }

    if !to_restore.is_empty() {
        let mut cmd = checkout.write_command();
        cmd.args(["restore", &format!("--source={oid}"), "--worktree", "--"]);
        for path in &to_restore {
            cmd.arg(path);
        }
        let output = run(&mut cmd)?;
        if !output.status.success() {
            return Err(operation_failure(
                tr(
                    "无法从此修订恢复文件到工作区",
                    "Could not restore the files from this revision",
                ),
                &output,
            ));
        }
        restored = to_restore.len();
    }

    for path in &to_remove {
        let abs = target.root.join(path);
        if abs.exists() {
            if abs.is_dir() {
                return Err(if is_zh() {
                    format!("目标路径 {} 是目录，无法覆盖删除", path.display())
                } else {
                    format!(
                        "{} is a directory and cannot be overwritten or deleted",
                        path.display()
                    )
                });
            }
            fs::remove_file(&abs).map_err(|e| {
                if is_zh() {
                    format!("无法删除本地文件 {}（{e}）", path.display())
                } else {
                    format!("Could not delete the local file {} ({e})", path.display())
                }
            })?;
            removed += 1;
        }
    }

    let short = oid.get(..8).unwrap_or(oid);
    let summary = match (restored, removed) {
        (1, 0) => {
            if is_zh() {
                format!("已从 {short} 恢复 {} 到本地工作区", to_restore[0].display())
            } else {
                format!(
                    "Restored {} from {short} to the working tree",
                    to_restore[0].display()
                )
            }
        }
        (r, 0) => {
            if is_zh() {
                format!("已从 {short} 恢复 {r} 个文件到本地工作区")
            } else {
                format!("Restored {r} files from {short} to the working tree")
            }
        }
        (0, 1) => {
            if is_zh() {
                format!("该修订已删除此文件，已移除本地 {}", to_remove[0].display())
            } else {
                format!(
                    "This revision deleted the file, so {} was removed locally",
                    to_remove[0].display()
                )
            }
        }
        (0, d) => {
            if is_zh() {
                format!("已按修订 {short} 移除本地 {d} 个文件")
            } else {
                format!("Removed {d} local files to match revision {short}")
            }
        }
        (r, d) => {
            if is_zh() {
                format!("已从 {short} 恢复 {r} 个文件并移除 {d} 个本地文件")
            } else {
                format!("Restored {r} files from {short} and removed {d} local files")
            }
        }
    };
    Ok(summary)
}

struct RawCommitMeta {
    tree_oid: String,
    author_name: String,
    author_email: String,
    author_date: String,
    committer_name: String,
    committer_email: String,
    committer_date: String,
    message: Vec<u8>,
}

fn read_raw_commit_meta(checkout: &Checkout, oid: &str) -> Result<RawCommitMeta, String> {
    // 必须传 `-z` 并去除尾随 `\0`，否则 `git log` 会在 `%B` 后额外追加 `\n`，导致多次历史改写累积空行。
    let data = checked(
        checkout.command().args([
            "log",
            "-1",
            "-z",
            "--no-show-signature",
            "--no-color",
            "--date=raw",
            "--format=%T%x00%an%x00%ae%x00%ad%x00%cn%x00%ce%x00%cd%x00%B",
            oid,
            "--",
        ]),
        tr("无法读取提交元数据", "Could not read the commit metadata"),
    )?;
    let stripped = data.strip_suffix(b"\0").unwrap_or(&data);
    let mut parts = stripped.splitn(8, |&b| b == 0);
    let mut next_str = || -> Result<String, String> {
        let bytes = parts
            .next()
            .ok_or(tr("提交元数据不完整", "The commit metadata is incomplete"))?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    };
    let tree_oid = next_str()?;
    let author_name = next_str()?;
    let author_email = next_str()?;
    let author_date = next_str()?;
    let committer_name = next_str()?;
    let committer_email = next_str()?;
    let committer_date = next_str()?;
    let message = parts
        .next()
        .ok_or(tr("提交说明缺失", "The commit message is missing"))?
        .to_vec();
    if !is_oid(tree_oid.as_bytes()) {
        return Err(tr("无效的树对象 ID", "Invalid tree object ID").into());
    }
    Ok(RawCommitMeta {
        tree_oid,
        author_name,
        author_email,
        author_date,
        committer_name,
        committer_email,
        committer_date,
        message,
    })
}

fn commit_tree_with_meta(
    checkout: &Checkout,
    tree_oid: &str,
    parent_oid: Option<&str>,
    meta: &RawCommitMeta,
    message_override: Option<&[u8]>,
) -> Result<String, String> {
    let mut cmd = checkout.write_command();
    cmd.args(["commit-tree", tree_oid]);
    if let Some(parent) = parent_oid {
        cmd.args(["-p", parent]);
    }
    cmd.env("GIT_AUTHOR_NAME", &meta.author_name)
        .env("GIT_AUTHOR_EMAIL", &meta.author_email)
        .env("GIT_AUTHOR_DATE", &meta.author_date)
        .env("GIT_COMMITTER_NAME", &meta.committer_name)
        .env("GIT_COMMITTER_EMAIL", &meta.committer_email)
        .env("GIT_COMMITTER_DATE", &meta.committer_date);
    let msg = message_override.unwrap_or(&meta.message);
    let output = run_piped(&mut cmd, msg)?;
    if !output.status.success() {
        return Err(operation_failure(
            tr(
                "无法生成新提交对象",
                "Could not create the new commit object",
            ),
            &output,
        ));
    }
    object_id(line_content(&output.stdout)?)
}

fn collect_affected_paths(files: &[ChangedFile]) -> Result<Vec<PathBuf>, String> {
    let mut set = BTreeSet::new();
    for file in files {
        validate_relative_path(&file.path)?;
        set.insert(file.path.clone());
        if let Some(old) = &file.previous_path {
            validate_relative_path(old)?;
            set.insert(old.clone());
        }
    }
    Ok(set.into_iter().collect())
}

/// Build a Git tree equal to `commit_oid`'s tree except every path in `affected_paths` is restored
/// to its exact state in `parent_oid` (or removed for root commits / added files), using an
/// isolated temporary `GIT_INDEX_FILE` without touching the working tree or real index.
fn build_tree_without_selected_changes(
    checkout: &Checkout,
    commit_oid: &str,
    parent_oid: Option<&str>,
    affected_paths: &[PathBuf],
) -> Result<String, String> {
    // 将临时索引创建在 `git_dir` 内部并关闭 `core.splitIndex`，避免跨文件系统或启用 splitIndex 时异常。
    let tmp_dir = tempfile::tempdir_in(&checkout.identity.git_dir).map_err(|e| {
        if is_zh() {
            format!("无法准备临时索引目录（{e}）")
        } else {
            format!("Could not prepare the temporary index directory ({e})")
        }
    })?;
    let tmp_index = tmp_dir.path().join("split.idx");

    let index_cmd = || {
        let mut cmd = checkout.write_command();
        cmd.env(
            "GIT_INDEX_FILE",
            crate::platform::git_path_for(&checkout.worktree.root, &tmp_index),
        )
        .args(["-c", "core.splitIndex=false"]);
        cmd
    };

    let read_out = run(index_cmd().args(["read-tree", commit_oid]))?;
    if !read_out.status.success() {
        return Err(operation_failure(
            tr(
                "无法载入提交树到临时索引",
                "Could not load the commit tree into the temporary index",
            ),
            &read_out,
        ));
    }

    let mut index_info_lines = Vec::new();
    let mut to_remove_set: BTreeSet<OsString> = BTreeSet::new();

    for path in affected_paths {
        // 使用 `-r -z` 递归读取条目，既拦截深层 submodule，又完整支持文件/目录（D/F）互换替换。
        let commit_ls = checked(
            checkout
                .command()
                .args(["ls-tree", "--full-tree", "-r", "-z", commit_oid, "--"])
                .arg(path),
            tr(
                "无法读取提交树条目",
                "Could not read the commit tree entries",
            ),
        )?;
        for entry in commit_ls.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            if entry.starts_with(b"160000 ") {
                return Err(tr(
                    "暂不支持拆分或丢弃子模块（submodule）条目的变更",
                    "Splitting or discarding submodule changes is not supported",
                )
                .into());
            }
            let (_, entry_path) = git::split_at_byte(entry, b'\t')
                .ok_or(tr("提交树条目格式无效", "Invalid commit tree entry format"))?;
            to_remove_set.insert(os_string(entry_path)?);
        }

        if let Some(parent) = parent_oid {
            let parent_ls = checked(
                checkout
                    .command()
                    .args(["ls-tree", "--full-tree", "-r", "-z", parent, "--"])
                    .arg(path),
                tr(
                    "无法读取父提交树条目",
                    "Could not read the parent commit tree entries",
                ),
            )?;
            for entry in parent_ls.split(|&b| b == 0).filter(|e| !e.is_empty()) {
                if entry.starts_with(b"160000 ") {
                    return Err(tr(
                        "暂不支持拆分或丢弃子模块（submodule）条目的变更",
                        "Splitting or discarding submodule changes is not supported",
                    )
                    .into());
                }
                // `ls-tree` outputs `<mode> <type> <object>\t<path>`.
                // `update-index -z --index-info` accepts `<mode> <object>\t<path>\0`.
                let (header, entry_path) = git::split_at_byte(entry, b'\t').ok_or(tr(
                    "父提交树条目格式无效",
                    "Invalid parent commit tree entry format",
                ))?;
                let mut fields = header.split(|&b| b == b' ');
                let mode = fields.next().ok_or(tr(
                    "父提交树条目缺少权限模式",
                    "The parent commit tree entry has no file mode",
                ))?;
                let _kind = fields.next().ok_or(tr(
                    "父提交树条目缺少对象类型",
                    "The parent commit tree entry has no object type",
                ))?;
                let oid = fields.next().ok_or(tr(
                    "父提交树条目缺少对象 ID",
                    "The parent commit tree entry has no object ID",
                ))?;
                index_info_lines.extend_from_slice(mode);
                index_info_lines.push(b' ');
                index_info_lines.extend_from_slice(oid);
                index_info_lines.push(b'\t');
                index_info_lines.extend_from_slice(entry_path);
                index_info_lines.push(0);
            }
        }
    }

    // 先移除 commit_oid 下的全部受影响路径（解决 D/F 冲突），再按 parent_oid 写回原条目。
    if !to_remove_set.is_empty() {
        let mut cmd = index_cmd();
        cmd.args(["update-index", "--force-remove", "--"]);
        for path in &to_remove_set {
            cmd.arg(path);
        }
        let out = run(&mut cmd)?;
        if !out.status.success() {
            return Err(operation_failure(
                tr(
                    "无法从临时索引移除选定路径",
                    "Could not remove the selected paths from the temporary index",
                ),
                &out,
            ));
        }
    }

    if !index_info_lines.is_empty() {
        let mut cmd = index_cmd();
        cmd.args(["update-index", "-z", "--index-info"]);
        let out = run_piped(&mut cmd, &index_info_lines)?;
        if !out.status.success() {
            return Err(operation_failure(
                tr(
                    "无法在临时索引中恢复父提交文件状态",
                    "Could not restore the parent file state in the temporary index",
                ),
                &out,
            ));
        }
    }

    let write_out = run(index_cmd().arg("write-tree"))?;
    if !write_out.status.success() {
        return Err(operation_failure(
            tr(
                "无法写出拆分后的提交树",
                "Could not write the split commit tree",
            ),
            &write_out,
        ));
    }
    object_id(line_content(&write_out.stdout)?)
}

fn validate_editable_ancestor_chain(
    checkout: &Checkout,
    commit_oid: &str,
    head_oid: &str,
    selected_files: &[ChangedFile],
) -> Result<(Commit, Vec<String>), String> {
    if !is_oid(commit_oid.as_bytes()) {
        return Err(tr("无效的提交 ID", "Invalid commit ID").into());
    }
    if selected_files.is_empty() {
        return Err(tr("未选择要操作的文件", "No file selected").into());
    }
    let commit = checkout.commit_metadata(commit_oid)?;
    if commit.parents.len() > 1 {
        return Err(tr(
            "不支持对合并提交执行部分变更拆分或丢弃",
            "Splitting or discarding part of a merge commit is not supported",
        )
        .into());
    }
    // Check commit_oid is an ancestor of HEAD.
    let anc = run(checkout
        .command()
        .args(["merge-base", "--is-ancestor", commit_oid, head_oid]))?;
    if !anc.status.success() {
        return Err(tr(
            "只能对当前分支（HEAD）历史链上的提交执行此操作",
            "This only works on commits in the history of the current branch (HEAD)",
        )
        .into());
    }

    let all_files = history::changed_files(&checkout.worktree.root, commit_oid)?;
    let selected_paths: BTreeSet<&Path> = selected_files.iter().map(|f| f.path.as_path()).collect();
    if all_files.is_empty() || selected_paths.len() >= all_files.len() {
        return Err(tr("所选更改已包含该提交的全部文件，请改用整条提交操作", "The selected changes cover every file in the commit. Use the whole-commit action instead").into());
    }

    // List commits in `commit_oid..head_oid` in oldest -> newest order and ensure no merges in between.
    let mut descendants = Vec::new();
    if commit_oid != head_oid {
        let out = checked(
            checkout.command().args([
                "rev-list",
                "--reverse",
                "--parents",
                &format!("{commit_oid}..{head_oid}"),
            ]),
            tr("无法读取后续提交链", "Could not read the later commits"),
        )?;
        for line in String::from_utf8_lossy(&out).lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.is_empty() {
                continue;
            }
            if parts.len() > 2 {
                return Err(tr("该提交与 HEAD 之间存在合并提交，无法安全改写线性历史", "There is a merge commit between this commit and HEAD, so the history cannot be safely rewritten").into());
            }
            descendants.push(parts[0].to_owned());
        }
    }
    Ok((commit, descendants))
}

/// Extract selected file changes from `commit_oid` into a brand-new commit right after it,
/// matching Rebased's in-memory `GitExtractSelectedChangesOperation`.
///
/// Because `first_commit` + `second_commit` produces the exact same tree as the original
/// `commit_oid`, every descendant commit up to `HEAD` keeps its tree untouched and the working
/// tree / index require zero modification and can never conflict.
pub fn extract_selected_changes(
    target: &WorktreeTarget,
    commit_oid: &str,
    files: &[ChangedFile],
    new_message: &str,
) -> Result<ExtractChangesOutcome, String> {
    let trimmed_msg = new_message.trim();
    if trimmed_msg.is_empty() {
        return Err(tr("请输入新提交的说明", "Enter a message for the new commit").into());
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let head = checkout.head()?;
    let head_oid = head
        .oid
        .as_deref()
        .ok_or(tr("当前分支尚无提交", "The current branch has no commits"))?;
    let (commit, descendants) =
        validate_editable_ancestor_chain(&checkout, commit_oid, head_oid, files)?;
    let parent_oid = commit.parents.first().map(String::as_str);
    let affected_paths = collect_affected_paths(files)?;

    let target_meta = read_raw_commit_meta(&checkout, commit_oid)?;
    let remaining_tree_oid =
        build_tree_without_selected_changes(&checkout, commit_oid, parent_oid, &affected_paths)?;
    if remaining_tree_oid == target_meta.tree_oid {
        return Err(tr(
            "所选文件在该提交中没有可拆分的差异",
            "The selected files have no changes to split in this commit",
        )
        .into());
    }
    if let Some(parent) = parent_oid {
        let parent_meta = read_raw_commit_meta(&checkout, parent)?;
        if remaining_tree_oid == parent_meta.tree_oid {
            return Err(tr("拆分后原提交将为空，请选择部分变更", "The original commit would be empty after the split. Select only some of the changes").into());
        }
    }

    // 1) Rewritten original commit without the selected changes.
    let first_commit = commit_tree_with_meta(
        &checkout,
        &remaining_tree_oid,
        parent_oid,
        &target_meta,
        None,
    )?;
    // 2) Extracted commit restoring the original commit's tree on top of `first_commit`.
    let mut msg_bytes = trimmed_msg.as_bytes().to_vec();
    msg_bytes.push(b'\n');
    let second_commit = commit_tree_with_meta(
        &checkout,
        &target_meta.tree_oid,
        Some(&first_commit),
        &target_meta,
        Some(&msg_bytes),
    )?;

    // 3) Re-parent every descendant commit in `commit_oid..HEAD` without modifying any tree.
    let mut prev = second_commit.clone();
    for desc_oid in &descendants {
        let desc_meta = read_raw_commit_meta(&checkout, desc_oid)?;
        prev = commit_tree_with_meta(
            &checkout,
            &desc_meta.tree_oid,
            Some(&prev),
            &desc_meta,
            None,
        )?;
    }

    // 4) Atomically advance HEAD via CAS (`old_head` guard).
    checkout.verify_head(&head)?;
    let update = run(checkout.write_command().args([
        "update-ref",
        "-m",
        "githalo: extract selected changes",
        "HEAD",
        &prev,
        head_oid,
    ]))?;
    if !update.status.success() {
        return Err(operation_failure(
            tr("无法更新分支指针", "Could not update the branch pointer"),
            &update,
        ));
    }

    Ok(ExtractChangesOutcome {
        rewritten_original_oid: first_commit,
        extracted_commit_oid: second_commit,
        new_head_oid: prev,
    })
}

/// Drop selected file changes from `commit_oid`, matching Rebased's "Drop Selected Changes".
/// - When `commit_oid == HEAD`: rewrites HEAD cleanly and syncs only the affected paths (refusing
///   if those paths have uncommitted edits).
/// - When `commit_oid != HEAD`: requires a clean working tree and replays descendants via
///   `git rebase --onto`, handing any conflict smoothly to the standard Rebase recovery banner.
pub fn drop_selected_changes(
    target: &WorktreeTarget,
    commit_oid: &str,
    files: &[ChangedFile],
) -> Result<DropChangesOutcome, String> {
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let head = checkout.head()?;
    let head_oid = head
        .oid
        .as_deref()
        .ok_or(tr("当前分支尚无提交", "The current branch has no commits"))?;
    let (commit, descendants) =
        validate_editable_ancestor_chain(&checkout, commit_oid, head_oid, files)?;
    let parent_oid = commit.parents.first().map(String::as_str);
    let affected_paths = collect_affected_paths(files)?;

    if commit_oid == head_oid {
        // Verify none of the affected paths have dirty staged/unstaged edits so we never lose work.
        let mut status_cmd = checkout.command();
        status_cmd.args(["status", "--porcelain=v1", "-z", "--"]);
        for path in &affected_paths {
            status_cmd.arg(path);
        }
        let dirty = checked(
            &mut status_cmd,
            tr(
                "无法检查受影响文件的工作区状态",
                "Could not check the working tree state of the affected files",
            ),
        )?;
        if !dirty.is_empty() {
            return Err(
                tr("所选文件在工作区或暂存区有未提交改动，请先暂存、提交或还原后再丢弃", "The selected files have uncommitted changes. Stage, commit or restore them before discarding").into(),
            );
        }
    } else if checkout.dirty_file_count()? > 0 {
        return Err(tr(
            "改写较早历史提交前，请先提交或暂存（Stash）当前工作区修改",
            "Commit or stash your current changes before rewriting an earlier commit",
        )
        .into());
    }

    let target_meta = read_raw_commit_meta(&checkout, commit_oid)?;
    let remaining_tree_oid =
        build_tree_without_selected_changes(&checkout, commit_oid, parent_oid, &affected_paths)?;
    if remaining_tree_oid == target_meta.tree_oid {
        return Err(tr(
            "所选文件在该提交中没有可丢弃的差异",
            "The selected files have no changes to discard in this commit",
        )
        .into());
    }
    let new_target_commit = commit_tree_with_meta(
        &checkout,
        &remaining_tree_oid,
        parent_oid,
        &target_meta,
        None,
    )?;

    checkout.verify_head(&head)?;

    if descendants.is_empty() {
        let update = run(checkout.write_command().args([
            "update-ref",
            "-m",
            "githalo: drop selected changes",
            "HEAD",
            &new_target_commit,
            head_oid,
        ]))?;
        if !update.status.success() {
            return Err(operation_failure(
                tr("无法更新 HEAD 提交", "Could not update the HEAD commit"),
                &update,
            ));
        }
        // Sync only the affected paths in both index and working tree; untouched dirty files stay intact.
        for path in &affected_paths {
            if history::revision_has_file(&checkout.worktree.root, &new_target_commit, path)? {
                let out = run(checkout
                    .write_command()
                    .args(["restore", "--source=HEAD", "--staged", "--worktree", "--"])
                    .arg(path))?;
                if !out.status.success() {
                    return Err(operation_failure(
                        tr(
                            "已更新提交，但同步工作区文件失败",
                            "The commit was updated, but syncing the working tree files failed",
                        ),
                        &out,
                    ));
                }
            } else {
                let out = run(checkout
                    .write_command()
                    .args(["rm", "-f", "--ignore-unmatch", "--"])
                    .arg(path))?;
                if !out.status.success() {
                    return Err(operation_failure(
                        tr(
                            "已更新提交，但清理新增文件失败",
                            "The commit was updated, but removing the new files failed",
                        ),
                        &out,
                    ));
                }
                let abs = checkout.worktree.root.join(path);
                if abs.is_file() {
                    let _ = fs::remove_file(abs);
                }
            }
        }
        return Ok(DropChangesOutcome::Dropped {
            new_head_oid: new_target_commit,
        });
    }

    // Earlier commit: replay descendants onto `new_target_commit` via `git rebase --onto`.
    let output =
        run(checkout
            .write_command()
            .args(["rebase", "--onto", &new_target_commit, commit_oid]))?;
    if output.status.success() {
        let updated = checkout.head()?;
        let new_head_oid = updated.oid.ok_or(tr(
            "改写完成后无法读取当前 HEAD",
            "Could not read HEAD after the rewrite",
        ))?;
        return Ok(DropChangesOutcome::Dropped { new_head_oid });
    }
    if let Ok(Some(status)) = rebase_ops::read_state(target) {
        return Ok(DropChangesOutcome::RebaseStopped {
            status: Box::new(status),
            details: command_details(&output),
        });
    }
    Err(operation_failure(
        tr(
            "无法从历史提交中丢弃选定更改",
            "Could not discard the selected changes from the commit",
        ),
        &output,
    ))
}
