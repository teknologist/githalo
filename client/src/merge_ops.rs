//! Git branch merge preview, execution, conflict resolution helpers, and commit/abort recovery.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use crate::{
    git::{
        self, WorktreeIdentity, checked, failure, line_content, object_id, os_string, run,
        worktree_identity,
    },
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

fn stale_merge() -> &'static str {
    tr(
        "进行中的合并状态已变化，请刷新后重试",
        "The merge in progress changed. Refresh and try again.",
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MergeMode {
    #[default]
    Default,
    NoFastForward,
    FastForwardOnly,
    Squash,
}

impl MergeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => tr(
                "标准合并（允许快进）",
                "Standard merge (allow fast-forward)",
            ),
            Self::NoFastForward => tr(
                "保留合并提交（--no-ff）",
                "Always create a merge commit (--no-ff)",
            ),
            Self::FastForwardOnly => tr("仅快进（--ff-only）", "Fast-forward only (--ff-only)"),
            Self::Squash => tr(
                "压缩合并到暂存区（--squash）",
                "Squash into the staging area (--squash)",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MergeRelation {
    AlreadyUpToDate,
    FastForward,
    ThreeWay,
}

impl MergeRelation {
    pub fn label(self) -> &'static str {
        match self {
            Self::AlreadyUpToDate => tr(
                "当前分支已包含目标提交（无需更新）",
                "The current branch already has the target commit (nothing to update)",
            ),
            Self::FastForward => tr("可以快进（Fast-forward）", "Can fast-forward"),
            Self::ThreeWay => tr(
                "已分叉，将执行三方合并",
                "The branches have diverged, so a three-way merge will run",
            ),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergeStatus {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    merge_head: String,
    merge_message: String,
    conflicts: Vec<PathBuf>,
    is_squash: bool,
}

impl MergeStatus {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn merge_head(&self) -> &str {
        &self.merge_head
    }

    pub fn merge_message(&self) -> &str {
        &self.merge_message
    }

    pub fn conflicts(&self) -> &[PathBuf] {
        &self.conflicts
    }

    pub fn is_squash(&self) -> bool {
        self.is_squash
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergePreview {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    head: ChangesHead,
    source_ref: OsString,
    source_display: String,
    source_oid: String,
    source_subject: String,
    relation: MergeRelation,
}

impl MergePreview {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn branch_ref(&self) -> Option<&OsStr> {
        self.head.branch_ref.as_deref()
    }

    pub fn head_oid(&self) -> Option<&str> {
        self.head.oid.as_deref()
    }

    pub fn source_ref(&self) -> &OsStr {
        &self.source_ref
    }

    pub fn source_display(&self) -> &str {
        &self.source_display
    }

    pub fn source_oid(&self) -> &str {
        &self.source_oid
    }

    pub fn source_subject(&self) -> &str {
        &self.source_subject
    }

    pub fn relation(&self) -> MergeRelation {
        self.relation
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MergeOutcome {
    AlreadyUpToDate,
    FastForwarded {
        new_head_oid: String,
    },
    Merged {
        new_head_oid: String,
    },
    Squashed,
    Stopped {
        status: Box<MergeStatus>,
        details: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MergeAbortOutcome {
    Aborted { head_oid: String },
}

/// Inspect whether the worktree currently has an in-progress merge (`MERGE_HEAD` or conflicted `--squash`).
pub fn read_state(target: &WorktreeTarget) -> Result<Option<MergeStatus>, String> {
    let checkout = Checkout::read(target)?;
    if let Some(merge_head) = checkout.pseudo_ref_oid("MERGE_HEAD")? {
        let head = checkout.head()?;
        let conflicts = checkout.unmerged_paths()?;
        let merge_message = read_merge_message(&checkout.identity.git_dir, "MERGE_MSG")
            .unwrap_or_else(|| format!("Merge commit {}", &merge_head[..merge_head.len().min(8)]));
        checkout.verify_head(&head)?;
        return Ok(Some(MergeStatus {
            worktree: target.clone(),
            identity: checkout.identity,
            head,
            merge_head,
            merge_message,
            conflicts,
            is_squash: false,
        }));
    }
    // 兼容 `git merge --squash`：Git 不创建 MERGE_HEAD，而是写入 SQUASH_MSG（无论仍在冲突中还是冲突已解决待提交/中止，均保留 MergeStatus）。
    if checkout.identity.git_dir.join("SQUASH_MSG").is_file() {
        let conflicts = checkout.unmerged_paths()?;
        let head = checkout.head()?;
        let merge_message = read_merge_message(&checkout.identity.git_dir, "SQUASH_MSG")
            .unwrap_or_else(|| "Squash merge".to_owned());
        checkout.verify_head(&head)?;
        return Ok(Some(MergeStatus {
            worktree: target.clone(),
            identity: checkout.identity,
            head,
            merge_head: "SQUASH".to_owned(),
            merge_message,
            conflicts,
            is_squash: true,
        }));
    }
    Ok(None)
}

/// Build a confirmation preview for merging `source_ref` (full refname like `refs/heads/feat` or `refs/remotes/origin/main`)
/// into the current checkout.
pub fn preview(target: &WorktreeTarget, source_ref: &OsStr) -> Result<MergePreview, String> {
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
        "当前分支尚无提交，无法执行合并",
        "The current branch has no commits, so merge is not possible",
    ))?;
    if head.branch_ref.as_deref() == Some(source_ref) {
        return Err(tr(
            "不能将当前分支合并到自身",
            "A branch cannot be merged into itself",
        )
        .into());
    }
    let source_oid = exact_ref_oid(&checkout, source_ref)?;
    let source_subject = checkout.commit_subject(&source_oid)?;
    let relation = if checkout.is_ancestor(&source_oid, head_oid)? {
        MergeRelation::AlreadyUpToDate
    } else if checkout.is_ancestor(head_oid, &source_oid)? {
        MergeRelation::FastForward
    } else {
        MergeRelation::ThreeWay
    };
    checkout.verify_head(&head)?;
    let raw = source_ref.to_string_lossy();
    let source_display = raw
        .strip_prefix("refs/heads/")
        .or_else(|| raw.strip_prefix("refs/remotes/"))
        .unwrap_or(&raw)
        .to_owned();
    Ok(MergePreview {
        worktree: target.clone(),
        identity: checkout.identity,
        head,
        source_ref: source_ref.to_os_string(),
        source_display,
        source_oid,
        source_subject,
        relation,
    })
}

/// Execute a previously previewed merge using `mode`.
pub fn execute(preview: &MergePreview, mode: MergeMode) -> Result<MergeOutcome, String> {
    let checkout = Checkout::read(&preview.worktree)?;
    if checkout.identity != preview.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&preview.head)?;
    checkout.ensure_idle()?;
    if exact_ref_oid(&checkout, &preview.source_ref)? != preview.source_oid {
        return Err(tr(
            "待合并分支已指向新的提交，请重新预览后合并",
            "The branch to merge now points to a new commit. Preview again and then merge",
        )
        .into());
    }
    let old_head_oid = preview.head.oid.as_deref().ok_or(tr(
        "当前分支尚无提交，无法执行合并",
        "The current branch has no commits, so merge is not possible",
    ))?;
    if preview.relation == MergeRelation::AlreadyUpToDate && mode != MergeMode::Squash {
        return Ok(MergeOutcome::AlreadyUpToDate);
    }

    if preview.source_ref.as_encoded_bytes().starts_with(b"-") {
        return Err(tr("待合并引用名无效", "The ref to merge is invalid").into());
    }
    let mut command = checkout.write_command();
    // 清空当前分支可能配置的 `branch.<name>.mergeoptions`，避免意外改变用户选择的合并模式。
    if let Some(branch_ref) = preview.head.branch_ref.as_deref()
        && let Some(branch_name) = branch_ref.as_encoded_bytes().strip_prefix(b"refs/heads/")
        && let Ok(name_os) = os_string(branch_name)
    {
        let mut clear_opt = OsString::from("branch.");
        clear_opt.push(&name_os);
        clear_opt.push(".mergeoptions=");
        command.arg("-c").arg(clear_opt);
    }
    command.args(["merge", "--no-edit"]);
    match mode {
        MergeMode::Default => {}
        MergeMode::NoFastForward => {
            command.arg("--no-ff");
        }
        MergeMode::FastForwardOnly => {
            command.arg("--ff-only");
        }
        MergeMode::Squash => {
            command.arg("--squash");
        }
    }
    command.arg(&preview.source_ref);

    let output = run(&mut command)?;
    if output.status.success() {
        if mode == MergeMode::Squash {
            return Ok(MergeOutcome::Squashed);
        }
        let head = checkout.head()?;
        let new_head_oid = head.oid.ok_or(tr(
            "合并后无法读取当前 HEAD",
            "Could not read HEAD after the merge",
        ))?;
        if new_head_oid == old_head_oid {
            return Ok(MergeOutcome::AlreadyUpToDate);
        }
        if new_head_oid == preview.source_oid {
            return Ok(MergeOutcome::FastForwarded { new_head_oid });
        }
        return Ok(MergeOutcome::Merged { new_head_oid });
    }

    if let Some(status) = read_state(&preview.worktree)? {
        return Ok(MergeOutcome::Stopped {
            status: Box::new(status),
            details: command_details(&output),
        });
    }

    Err(operation_failure(
        tr("无法执行合并", "Could not run the merge"),
        &output,
    ))
}

/// Stage a resolved conflict path during an in-progress merge.
pub fn mark_resolved(status: &MergeStatus, path: &Path) -> Result<(), String> {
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

/// Complete an in-progress merge once all conflicts have been resolved and staged.
pub fn commit_merge(status: &MergeStatus, message: Option<&str>) -> Result<String, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_status(&checkout, status)?;
    let conflicts = checkout.unmerged_paths()?;
    if !conflicts.is_empty() {
        return Err(if is_zh() {
            format!(
                "仍有未解决的冲突文件（{}），请先解决并暂存后再提交合并",
                join_paths(&conflicts)
            )
        } else {
            format!(
                "There are still unresolved conflict files ({}). Resolve and stage them, then commit the merge",
                join_paths(&conflicts)
            )
        });
    }
    let mut cmd = checkout.write_command();
    if let Some(msg) = message.map(str::trim).filter(|m| !m.is_empty()) {
        cmd.args(["commit", "-m", msg]);
    } else if status.is_squash {
        let squash_msg = checkout.identity.git_dir.join("SQUASH_MSG");
        if squash_msg.is_file() {
            cmd.arg("commit").arg("-F").arg(&squash_msg);
        } else {
            cmd.args(["commit", "--no-edit"]);
        }
    } else {
        cmd.args(["commit", "--no-edit"]);
    }
    let output = run(&mut cmd)?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法完成合并提交", "Could not complete the merge commit"),
            &output,
        ));
    }
    if status.is_squash {
        let _ = fs::remove_file(checkout.identity.git_dir.join("SQUASH_MSG"));
    } else if checkout.pseudo_ref_oid("MERGE_HEAD")?.is_some() {
        return Err(tr(
            "合并提交后仍检测到 MERGE_HEAD，请检查工作树",
            "MERGE_HEAD still exists after the merge commit. Check the worktree",
        )
        .into());
    }
    let head = checkout.head()?;
    head.oid.ok_or_else(|| {
        tr(
            "合并提交后无法读取当前 HEAD",
            "Could not read HEAD after the merge commit",
        )
        .into()
    })
}

/// Abort an in-progress merge and restore HEAD, index, and worktree.
pub fn abort_merge(status: &MergeStatus) -> Result<MergeAbortOutcome, String> {
    let checkout = Checkout::read(&status.worktree)?;
    verify_status(&checkout, status)?;
    if status.is_squash {
        // `--squash` 冲突无 MERGE_HEAD，不能用 `git merge --abort`，需用 `git reset --merge` 并清理 SQUASH_MSG。
        let output = run(checkout.write_command().args(["reset", "--merge"]))?;
        if !output.status.success() {
            return Err(operation_failure(
                tr("无法中止压缩合并", "Could not abort the squash merge"),
                &output,
            ));
        }
        let _ = fs::remove_file(checkout.identity.git_dir.join("SQUASH_MSG"));
        let head = checkout.head()?;
        let head_oid = head.oid.ok_or(tr(
            "中止压缩合并后无法读取当前 HEAD",
            "Could not read HEAD after aborting the squash merge",
        ))?;
        return Ok(MergeAbortOutcome::Aborted { head_oid });
    }
    let output = run(checkout.write_command().args(["merge", "--abort"]))?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("无法中止合并", "Could not abort the merge"),
            &output,
        ));
    }
    if checkout.pseudo_ref_oid("MERGE_HEAD")?.is_some() {
        return Err(tr(
            "合并中止后仍检测到 MERGE_HEAD，请检查工作树",
            "MERGE_HEAD still exists after aborting the merge. Check the worktree",
        )
        .into());
    }
    let head = checkout.head()?;
    let head_oid = head.oid.ok_or(tr(
        "中止合并后无法读取当前 HEAD",
        "Could not read HEAD after aborting the merge",
    ))?;
    Ok(MergeAbortOutcome::Aborted { head_oid })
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
        if self.pseudo_ref_oid("MERGE_HEAD")?.is_some() {
            return Err(tr(
                "当前工作树已有进行中的合并，请先完成或中止",
                "A merge is already in progress in this worktree. Finish or abort it first",
            )
            .into());
        }
        for pseudo in ["CHERRY_PICK_HEAD", "REVERT_HEAD"] {
            if self.pseudo_ref_oid(pseudo)?.is_some() {
                return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into());
            }
        }
        for marker in ["rebase-merge", "rebase-apply", "sequencer"] {
            match fs::symlink_metadata(self.identity.git_dir.join(marker)) {
                Ok(_) => return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("无法检查 Git 进行中状态（{error}）")),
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

fn verify_status(checkout: &Checkout, status: &MergeStatus) -> Result<(), String> {
    if checkout.identity != status.identity {
        return Err(stale_worktree().into());
    }
    checkout.verify_head(&status.head)?;
    if status.is_squash {
        if !checkout.identity.git_dir.join("SQUASH_MSG").is_file() {
            return Err(stale_merge().into());
        }
        return Ok(());
    }
    let current = checkout.pseudo_ref_oid("MERGE_HEAD")?;
    if current.as_deref() != Some(status.merge_head.as_str()) {
        return Err(stale_merge().into());
    }
    Ok(())
}

fn read_merge_message(git_dir: &Path, filename: &str) -> Option<String> {
    let text = fs::read_to_string(git_dir.join(filename)).ok()?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))?;
    Some(line.to_owned())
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
