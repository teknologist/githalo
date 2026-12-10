//! Three-way conflict inspection & resolution, working-tree file rollback, and commit amend.

use crate::wsl::GitCommandExt as _;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Output, Stdio},
};

use crate::{
    git::{
        self, WorktreeIdentity, checked, failure, is_oid, line_content, object_id, os_string, run,
        worktree_identity,
    },
    i18n::{is_zh, tr},
    staging::{ChangeKind, ChangesHead, DiffSide, FileChange},
    worktree::WorktreeTarget,
};

const MAX_PREVIEW_BYTES: usize = 256 * 1024;
fn stale_worktree() -> &'static str {
    tr(
        "工作树、当前分支或 HEAD 已变更，请刷新后重试",
        "The worktree, current branch or HEAD changed. Refresh and try again.",
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConflictSide {
    pub oid: String,
    pub content: String,
    pub binary: bool,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThreeWayConflict {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    pub path: PathBuf,
    pub operation_label: String,
    pub yours_label: String,
    pub theirs_label: String,
    pub base: Option<ConflictSide>,
    pub yours: Option<ConflictSide>,
    pub theirs: Option<ConflictSide>,
    pub working_copy: Option<String>,
    complete_working_text: bool,
}

impl ThreeWayConflict {
    /// An editable seed must represent the working file completely and round-trip as UTF-8.
    pub fn editable_working_copy(&self) -> Option<&str> {
        let sides_complete = [self.yours.as_ref(), self.theirs.as_ref()]
            .into_iter()
            .flatten()
            .all(|s| !s.binary && !s.truncated);
        (self.complete_working_text && sides_complete)
            .then_some(self.working_copy.as_deref())
            .flatten()
    }

    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConflictStrategy {
    AcceptYours,
    AcceptTheirs,
    KeepBothYoursFirst,
    KeepBothTheirsFirst,
    CustomContent(String),
}

/// Read Base (stage 1), Yours (stage 2), Theirs (stage 3), and current working-copy text for a conflicted path.
pub fn read_conflict(target: &WorktreeTarget, path: &Path) -> Result<ThreeWayConflict, String> {
    verify_relative_path(&target.root, path)?;
    let checkout = Checkout::read(target)?;
    let stages = checkout.conflict_stages(path)?;
    if stages.is_empty() {
        return Err(if is_zh() {
            format!("文件 {} 当前未处于冲突状态", path.display())
        } else {
            format!("{} is not in a conflict state", path.display())
        });
    }
    let (operation_label, yours_label, theirs_label) = checkout.conflict_labels();
    let base = stages
        .iter()
        .find(|(s, _, _)| *s == 1)
        .map(|(_, mode, oid)| checkout.read_blob_preview(mode, oid))
        .transpose()?;
    let yours = stages
        .iter()
        .find(|(s, _, _)| *s == 2)
        .map(|(_, mode, oid)| checkout.read_blob_preview(mode, oid))
        .transpose()?;
    let theirs = stages
        .iter()
        .find(|(s, _, _)| *s == 3)
        .map(|(_, mode, oid)| checkout.read_blob_preview(mode, oid))
        .transpose()?;
    let (working_copy, complete_working_text) =
        match read_file_bounded(&target.root.join(path), MAX_PREVIEW_BYTES) {
            Ok((bytes, truncated)) => {
                let text = std::str::from_utf8(&bytes).ok();
                let safe = !truncated && text.is_some() && !bytes.contains(&0);
                let preview = if bytes[..bytes.len().min(8192)].contains(&0) {
                    tr("（二进制文件）", "(binary file)").to_owned()
                } else {
                    let mut preview = String::from_utf8_lossy(&bytes).into_owned();
                    if truncated {
                        preview.push_str(tr(
                            "\n… 内容较大，仅预览前 256 KiB …",
                            "\n… Large content, showing only the first 256 KiB …",
                        ));
                    }
                    preview
                };
                (Some(preview), safe)
            }
            Err(_) => (None, false),
        };
    Ok(ThreeWayConflict {
        worktree: target.clone(),
        identity: checkout.identity,
        path: path.to_path_buf(),
        operation_label,
        yours_label,
        theirs_label,
        base,
        yours,
        theirs,
        working_copy,
        complete_working_text,
    })
}

/// Resolve a conflicted path according to `strategy` and stage the resolution in the Git index.
pub fn resolve_conflict(
    conflict: &ThreeWayConflict,
    strategy: &ConflictStrategy,
) -> Result<(), String> {
    verify_relative_path(&conflict.worktree.root, &conflict.path)?;
    let checkout = Checkout::read(&conflict.worktree)?;
    if checkout.identity != conflict.identity {
        return Err(stale_worktree().into());
    }
    let stages = checkout.conflict_stages(&conflict.path)?;
    if stages.is_empty() {
        return Err(tr(
            "该文件的冲突已解决或状态已变化，请刷新",
            "The conflict in this file was resolved or changed. Refresh and try again",
        )
        .into());
    }
    let base_entry = stages
        .iter()
        .find(|(s, _, _)| *s == 1)
        .map(|(_, m, o)| (m.as_str(), o.as_str()));
    let yours_entry = stages
        .iter()
        .find(|(s, _, _)| *s == 2)
        .map(|(_, m, o)| (m.as_str(), o.as_str()));
    let theirs_entry = stages
        .iter()
        .find(|(s, _, _)| *s == 3)
        .map(|(_, m, o)| (m.as_str(), o.as_str()));
    let full = conflict.worktree.root.join(&conflict.path);

    match strategy {
        ConflictStrategy::AcceptYours => {
            if let Some((mode, oid)) = yours_entry {
                checkout.resolve_single_side(&conflict.path, "--ours", mode, oid)?;
            } else {
                checked(
                    checkout
                        .write_command()
                        .args(["rm", "--force", "--quiet", "--"])
                        .arg(&conflict.path),
                    tr(
                        "无法按本地版本删除冲突文件",
                        "Could not delete the conflict file using the local version",
                    ),
                )?;
            }
        }
        ConflictStrategy::AcceptTheirs => {
            if let Some((mode, oid)) = theirs_entry {
                checkout.resolve_single_side(&conflict.path, "--theirs", mode, oid)?;
            } else {
                checked(
                    checkout
                        .write_command()
                        .args(["rm", "--force", "--quiet", "--"])
                        .arg(&conflict.path),
                    tr(
                        "无法按传入版本删除冲突文件",
                        "Could not delete the conflict file using the incoming version",
                    ),
                )?;
            }
        }
        ConflictStrategy::KeepBothYoursFirst | ConflictStrategy::KeepBothTheirsFirst => {
            let (Some((y_mode, y_oid)), Some((t_mode, t_oid))) = (yours_entry, theirs_entry) else {
                return Err(
                    tr("删除/修改冲突缺少其中一侧内容，请选择「采用本地」或「采用传入」", "One side of the delete/modify conflict has no content. Choose \"Use local\" or \"Use incoming\"").into(),
                );
            };
            if y_mode == "160000" || t_mode == "160000" || y_mode == "120000" || t_mode == "120000"
            {
                return Err(tr(
                    "子模块或符号链接无法合并双方内容，请选择保留单侧",
                    "Submodules and symlinks cannot be merged. Keep one side",
                )
                .into());
            }
            let y_bytes = checkout.read_blob_raw(y_oid)?;
            let t_bytes = checkout.read_blob_raw(t_oid)?;
            if y_bytes[..y_bytes.len().min(8192)].contains(&0)
                || t_bytes[..t_bytes.len().min(8192)].contains(&0)
            {
                return Err(tr(
                    "二进制文件无法合并双方内容，请选择保留单侧",
                    "Binary files cannot be merged. Keep one side",
                )
                .into());
            }
            let yours_first = matches!(strategy, ConflictStrategy::KeepBothYoursFirst);
            let combined = if let Some((b_mode, b_oid)) = base_entry
                && b_mode != "160000"
                && b_mode != "120000"
            {
                let b_bytes = checkout.read_blob_raw(b_oid)?;
                if b_bytes[..b_bytes.len().min(8192)].contains(&0) {
                    concat_both_bytes(&y_bytes, &t_bytes, yours_first)
                } else {
                    checkout.merge_both_hunks(&b_bytes, &y_bytes, &t_bytes, yours_first)?
                }
            } else {
                concat_both_bytes(&y_bytes, &t_bytes, yours_first)
            };
            write_file_bytes(&full, &combined)?;
            #[cfg(unix)]
            if y_mode == "100755" || t_mode == "100755" {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&full) {
                    let mut perms = meta.permissions();
                    perms.set_mode(perms.mode() | 0o111);
                    let _ = fs::set_permissions(&full, perms);
                }
            }
            checked(
                checkout
                    .write_command()
                    .args(["add", "--"])
                    .arg(&conflict.path),
                tr("无法暂存合并后的文件", "Could not stage the merged file"),
            )?;
        }
        ConflictStrategy::CustomContent(content) => {
            if conflict.editable_working_copy().is_none() {
                return Err(tr("当前仅有预览，无法作为完整合并结果写入。可采用一侧完整文件，或在外部编辑后暂存。", "Only a preview is available, so it cannot be saved as the full merge result. Use one full side, or edit the file elsewhere and stage it.").into());
            }
            if unresolved_blocks(content) > 0 || has_conflict_markers_bytes(content.as_bytes()) {
                return Err(tr("自定义内容仍包含冲突标记（<<<<<<< / >>>>>>>），请清理后再保存", "The custom content still has conflict markers (<<<<<<< / >>>>>>>). Remove them and save again").into());
            }
            write_file_bytes(&full, content.as_bytes())?;
            checked(
                checkout
                    .write_command()
                    .args(["add", "--"])
                    .arg(&conflict.path),
                tr(
                    "无法暂存手工解决后的文件",
                    "Could not stage the manually resolved file",
                ),
            )?;
        }
    }

    if !checkout.conflict_stages(&conflict.path)?.is_empty() {
        return Err(if is_zh() {
            format!(
                "文件 {} 仍处于未合并状态，请刷新后检查",
                conflict.path.display()
            )
        } else {
            format!(
                "{} is still unmerged. Refresh and check again",
                conflict.path.display()
            )
        });
    }
    Ok(())
}

/// Discard local uncommitted changes for a single file on the selected side (`Staged` or `Unstaged`).
pub fn rollback_file(
    target: &WorktreeTarget,
    expected_head: &ChangesHead,
    side: DiffSide,
    file: &FileChange,
) -> Result<(), String> {
    verify_relative_path(&target.root, &file.path)?;
    if let Some(prev) = &file.previous_path {
        verify_relative_path(&target.root, prev)?;
    }
    if matches!(file.kind, ChangeKind::Conflicted(_)) {
        return Err(tr("冲突文件请使用三方解冲突或中止当前操作，不能直接 Rollback", "For conflict files, use the three-way merge or abort the current operation. Rollback is not allowed").into());
    }
    let checkout = Checkout::read(target)?;
    checkout.verify_head(expected_head)?;

    match (side, &file.kind) {
        (DiffSide::Unstaged, ChangeKind::Untracked) => {
            remove_untracked_path(&target.root, &file.path)
        }
        (DiffSide::Unstaged, _) => {
            let output = run(checkout
                .write_command()
                .args(["restore", "--worktree", "--"])
                .arg(&file.path))?;
            if !output.status.success() {
                return Err(operation_failure(
                    tr(
                        "无法回滚工作区改动",
                        "Could not roll back the working tree changes",
                    ),
                    &output,
                ));
            }
            Ok(())
        }
        (DiffSide::Staged, _) => {
            let head_oid = expected_head.oid.as_deref();
            let mut paths_in_head = Vec::new();
            let mut paths_new = Vec::new();
            let mut candidate_paths = vec![file.path.as_path()];
            if let Some(prev) = file.previous_path.as_deref()
                && matches!(file.kind, ChangeKind::Renamed)
            {
                candidate_paths.push(prev);
            }
            for p in candidate_paths {
                if let Some(oid) = head_oid
                    && checkout.path_exists_in_tree(oid, p)?
                {
                    paths_in_head.push(p);
                } else {
                    paths_new.push(p);
                }
            }
            if !paths_new.is_empty() {
                let output = run(checkout
                    .write_command()
                    .args(["rm", "--force", "--quiet", "--"])
                    .args(&paths_new))?;
                if !output.status.success() {
                    return Err(operation_failure(
                        tr(
                            "无法移除新暂存文件",
                            "Could not remove the newly staged file",
                        ),
                        &output,
                    ));
                }
            }
            if !paths_in_head.is_empty()
                && let Some(oid) = head_oid
            {
                let output = run(checkout
                    .write_command()
                    .args(["restore", "--staged", "--worktree"])
                    .arg(format!("--source={oid}"))
                    .arg("--")
                    .args(&paths_in_head))?;
                if !output.status.success() {
                    return Err(operation_failure(
                        tr(
                            "无法将已暂存文件回滚到 HEAD",
                            "Could not roll back the staged file to HEAD",
                        ),
                        &output,
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Batch rollback multiple uncommitted files in minimal Git subprocesses.
///
/// - Staged new files (not in `HEAD`) are removed from index & working tree via `git rm --force`.
/// - Staged tracked files (in `HEAD`) are restored in both index & working tree to `HEAD`.
/// - Unstaged tracked files are restored in working tree from index.
/// - Untracked paths are removed safely from disk (refusing nested `.git` directories).
pub fn rollback_files(
    target: &WorktreeTarget,
    expected_head: &ChangesHead,
    items: &[(DiffSide, FileChange)],
) -> Result<usize, String> {
    if items.is_empty() {
        return Ok(0);
    }
    for (_, file) in items {
        verify_relative_path(&target.root, &file.path)?;
        if let Some(prev) = &file.previous_path {
            verify_relative_path(&target.root, prev)?;
        }
        if matches!(file.kind, ChangeKind::Conflicted(_)) {
            return Err(if is_zh() {
                format!(
                    "冲突文件 {} 请使用三方解冲突或中止当前操作，不能直接 Rollback",
                    file.path.display()
                )
            } else {
                format!(
                    "For the conflict file {}, use the three-way merge or abort the current operation. Rollback is not allowed",
                    file.path.display()
                )
            });
        }
    }

    let checkout = Checkout::read(target)?;
    checkout.verify_head(expected_head)?;

    let mut staged_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut unstaged_tracked: BTreeSet<PathBuf> = BTreeSet::new();
    let mut untracked_paths: BTreeSet<PathBuf> = BTreeSet::new();
    let mut count = 0usize;
    let mut seen_files: BTreeSet<PathBuf> = BTreeSet::new();

    for (side, file) in items {
        if seen_files.insert(file.path.clone()) {
            count += 1;
        }
        match (side, &file.kind) {
            (DiffSide::Staged, _) => {
                staged_paths.insert(file.path.clone());
                if let Some(prev) = &file.previous_path
                    && matches!(file.kind, ChangeKind::Renamed)
                {
                    staged_paths.insert(prev.clone());
                }
            }
            (DiffSide::Unstaged, ChangeKind::Untracked) => {
                untracked_paths.insert(file.path.clone());
            }
            (DiffSide::Unstaged, _) => {
                unstaged_tracked.insert(file.path.clone());
            }
        }
    }

    // Paths already rolled back to HEAD via `Staged` do not need a redundant worktree restore.
    unstaged_tracked.retain(|p| !staged_paths.contains(p));
    untracked_paths.retain(|p| !staged_paths.contains(p));

    if !staged_paths.is_empty() {
        let head_oid = expected_head.oid.as_deref();
        let existing_in_head: BTreeSet<PathBuf> = if let Some(oid) = head_oid {
            let output = run(checkout
                .command()
                .args(["ls-tree", "-r", "--name-only", "-z", oid, "--"])
                .args(&staged_paths))?;
            if !output.status.success() {
                return Err(operation_failure(
                    tr(
                        "无法查询 HEAD 中的文件列表",
                        "Could not list the files in HEAD",
                    ),
                    &output,
                ));
            }
            let mut set = BTreeSet::new();
            for raw in output.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
                set.insert(PathBuf::from(os_string(raw)?));
            }
            set
        } else {
            BTreeSet::new()
        };

        let mut paths_in_head = Vec::new();
        let mut paths_new = Vec::new();
        for p in &staged_paths {
            if existing_in_head.contains(p) {
                paths_in_head.push(p.as_path());
            } else {
                paths_new.push(p.as_path());
            }
        }

        if !paths_new.is_empty() {
            let output = run(checkout
                .write_command()
                .args(["rm", "--force", "--quiet", "--"])
                .args(&paths_new))?;
            if !output.status.success() {
                return Err(operation_failure(
                    tr(
                        "无法移除新暂存文件",
                        "Could not remove the newly staged file",
                    ),
                    &output,
                ));
            }
        }
        if !paths_in_head.is_empty()
            && let Some(oid) = head_oid
        {
            let output = run(checkout
                .write_command()
                .args(["restore", "--staged", "--worktree"])
                .arg(format!("--source={oid}"))
                .arg("--")
                .args(&paths_in_head))?;
            if !output.status.success() {
                return Err(operation_failure(
                    tr(
                        "无法将已暂存文件回滚到 HEAD",
                        "Could not roll back the staged file to HEAD",
                    ),
                    &output,
                ));
            }
        }
    }

    if !unstaged_tracked.is_empty() {
        let output = run(checkout
            .write_command()
            .args(["restore", "--worktree", "--"])
            .args(&unstaged_tracked))?;
        if !output.status.success() {
            return Err(operation_failure(
                tr(
                    "无法回滚工作区改动",
                    "Could not roll back the working tree changes",
                ),
                &output,
            ));
        }
    }

    for path in &untracked_paths {
        remove_untracked_path(&target.root, path)?;
    }

    Ok(count)
}

fn remove_untracked_path(root: &Path, path: &Path) -> Result<(), String> {
    verify_relative_path(root, path)?;
    let full = root.join(path);
    let meta = fs::symlink_metadata(&full).map_err(|e| {
        if is_zh() {
            format!("无法访问未跟踪路径 {}（{e}）", path.display())
        } else {
            format!(
                "Could not access the untracked path {} ({e})",
                path.display()
            )
        }
    })?;
    if meta.file_type().is_symlink() {
        fs::remove_file(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除符号链接 {}（{e}）", path.display())
            } else {
                format!("Could not delete the symlink {} ({e})", path.display())
            }
        })?;
    } else if meta.is_dir() {
        if contains_nested_git(&full) {
            return Err(tr("未跟踪目录包含嵌套 Git 仓库，为安全起见拒绝自动删除", "The untracked folder contains a nested Git repository, so it was not deleted automatically for safety").into());
        }
        fs::remove_dir_all(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除未跟踪目录 {}（{e}）", path.display())
            } else {
                format!(
                    "Could not delete the untracked folder {} ({e})",
                    path.display()
                )
            }
        })?;
    } else {
        fs::remove_file(&full).map_err(|e| {
            if is_zh() {
                format!("无法删除未跟踪文件 {}（{e}）", path.display())
            } else {
                format!(
                    "Could not delete the untracked file {} ({e})",
                    path.display()
                )
            }
        })?;
    }
    Ok(())
}

fn contains_nested_git(root: &Path) -> bool {
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > 64 || visited > 50_000 {
            return true;
        }
        if fs::symlink_metadata(dir.join(".git")).is_ok() {
            return true;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 50_000 {
                return true;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            if entry.file_name() == ".git" {
                return true;
            }
            stack.push((entry.path(), depth + 1));
        }
    }
    false
}

/// Read the full raw commit message of `HEAD` (used to prefill Amend).
pub fn read_head_message(target: &WorktreeTarget) -> Result<String, String> {
    let checkout = Checkout::read(target)?;
    let head = checkout.head()?;
    let oid = head.oid.ok_or(tr(
        "当前分支尚无提交，无法 Amend",
        "The current branch has no commits, so Amend is not possible",
    ))?;
    let data = checked(
        checkout.command().args([
            "log",
            "-1",
            "--no-show-signature",
            "--format=%B",
            &oid,
            "--",
        ]),
        tr(
            "无法读取最近一次提交说明",
            "Could not read the latest commit message",
        ),
    )?;
    Ok(String::from_utf8_lossy(&data).trim_end().to_owned())
}

/// Amend `HEAD` with currently staged changes and `message`.
pub fn amend_commit(
    target: &WorktreeTarget,
    expected_head_oid: &str,
    message: &str,
) -> Result<String, String> {
    if !is_oid(expected_head_oid.as_bytes()) {
        return Err(tr("无效的提交 ID", "Invalid commit ID").into());
    }
    if message.trim().is_empty() || message.contains('\0') {
        return Err(tr("请输入有效的提交信息", "Enter a valid commit message").into());
    }
    let checkout = Checkout::read(target)?;
    checkout.ensure_idle()?;
    let conflicts = checkout.unmerged_paths()?;
    if !conflicts.is_empty() {
        return Err(tr(
            "暂存区仍有未解决的冲突，无法执行 Amend",
            "There are unresolved conflicts in the staging area, so Amend is not possible",
        )
        .into());
    }
    let head = checkout.head()?;
    if head.oid.as_deref() != Some(expected_head_oid) {
        return Err(stale_worktree().into());
    }

    let mut cmd = checkout.write_command();
    cmd.args(["commit", "--amend", "--file=-"]);
    let output = run_with_stdin(
        &mut cmd,
        message.as_bytes(),
        tr("Git Amend 提交", "Git Amend"),
    )?;
    if !output.status.success() {
        return Err(operation_failure(
            tr("Amend 提交失败", "Amend failed"),
            &output,
        ));
    }
    let new_head = checkout.head()?;
    new_head.oid.ok_or_else(|| {
        tr(
            "Amend 提交后无法读取当前 HEAD",
            "Could not read HEAD after Amend",
        )
        .into()
    })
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

    fn pseudo_ref_exists(&self, name: &str) -> bool {
        if !self.identity.git_dir.join("reftable").exists()
            && matches!(
                fs::symlink_metadata(self.identity.git_dir.join(name)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
        {
            return false;
        }
        let spec = format!("{name}^{{commit}}");
        run(self
            .command()
            .args(["rev-parse", "--verify", "--quiet", &spec]))
        .is_ok_and(|out| out.status.success())
    }

    fn ensure_idle(&self) -> Result<(), String> {
        for pseudo in ["CHERRY_PICK_HEAD", "MERGE_HEAD", "REVERT_HEAD"] {
            if self.pseudo_ref_exists(pseudo) {
                return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into());
            }
        }
        for marker in ["rebase-merge", "rebase-apply", "sequencer"] {
            match fs::symlink_metadata(self.identity.git_dir.join(marker)) {
                Ok(_) => return Err(tr("当前工作树已有进行中的 Git 操作，请先完成或中止", "A Git operation is already in progress in this worktree. Finish or abort it first").into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(if is_zh() { format!("无法检查 Git 进行中状态（{error}）") } else { format!("Could not check the Git operation state ({error})") }),
            }
        }
        Ok(())
    }

    fn conflict_labels(&self) -> (String, String, String) {
        if self.identity.git_dir.join("rebase-merge").is_dir()
            || self.identity.git_dir.join("rebase-apply").is_dir()
        {
            (
                tr("Rebase 冲突", "Rebase conflict").into(),
                tr("目标基底（Onto / Stage 2）", "Target base (Onto / Stage 2)").into(),
                tr(
                    "正在重放的提交（Replaying / Stage 3）",
                    "Commit being replayed (Replaying / Stage 3)",
                )
                .into(),
            )
        } else if self.pseudo_ref_exists("MERGE_HEAD") {
            (
                tr("合并冲突", "Merge conflict").into(),
                tr("本地当前分支（Yours）", "Current local branch (Yours)").into(),
                tr("待合并分支（Theirs）", "Branch being merged (Theirs)").into(),
            )
        } else if self.pseudo_ref_exists("CHERRY_PICK_HEAD") {
            (
                tr("Cherry-pick 冲突", "Cherry-pick conflict").into(),
                tr("本地当前分支（Yours）", "Current local branch (Yours)").into(),
                tr("所选提交（Theirs）", "Selected commit (Theirs)").into(),
            )
        } else if self.pseudo_ref_exists("REVERT_HEAD") {
            (
                tr("Revert 冲突", "Revert conflict").into(),
                tr("本地当前分支（Yours）", "Current local branch (Yours)").into(),
                tr("反向变更（Theirs）", "Reversed change (Theirs)").into(),
            )
        } else {
            (
                tr("冲突解决", "Conflict resolution").into(),
                tr("本地版本（Yours）", "Local version (Yours)").into(),
                tr("传入版本（Theirs）", "Incoming version (Theirs)").into(),
            )
        }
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

    fn conflict_stages(&self, path: &Path) -> Result<Vec<(u8, String, String)>, String> {
        let output = checked(
            self.command()
                .args(["ls-files", "--unmerged", "-z", "--"])
                .arg(path),
            tr(
                "无法读取冲突阶段信息",
                "Could not read the conflict stage info",
            ),
        )?;
        let mut stages = Vec::new();
        for row in output.split(|&byte| byte == 0).filter(|r| !r.is_empty()) {
            let (meta, entry_path) = git::split_at_byte(row, b'\t').ok_or(tr(
                "Git 返回了无效的索引记录",
                "Git returned an invalid index record",
            ))?;
            if Path::new(&os_string(entry_path)?) != path {
                continue;
            }
            let meta_str = std::str::from_utf8(meta)
                .map_err(|_| tr("无效的索引元数据", "Invalid index metadata"))?;
            let mut parts = meta_str.split_ascii_whitespace();
            let mode = parts
                .next()
                .ok_or(tr("缺失文件模式", "Missing file mode"))?;
            let oid = parts.next().ok_or(tr("缺失对象 ID", "Missing object ID"))?;
            let stage: u8 = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or(tr("无效的索引阶段", "Invalid index stage"))?;
            if is_oid(oid.as_bytes()) {
                stages.push((stage, mode.to_owned(), oid.to_owned()));
            }
        }
        Ok(stages)
    }

    fn resolve_single_side(
        &self,
        path: &Path,
        side_flag: &str,
        mode: &str,
        oid: &str,
    ) -> Result<(), String> {
        let label = if side_flag == "--ours" {
            tr("本地版本", "local version")
        } else {
            tr("传入版本", "incoming version")
        };
        let checkout_out = run(self
            .write_command()
            .args(["checkout", side_flag, "--"])
            .arg(path))?;
        if checkout_out.status.success() {
            let add_out = run(self.write_command().args(["add", "--"]).arg(path))?;
            if add_out.status.success() && self.conflict_stages(path)?.is_empty() {
                return Ok(());
            }
        }
        if mode == "160000" {
            let mut entry = Vec::new();
            entry.extend_from_slice(format!("160000 {oid}\t").as_bytes());
            entry.extend_from_slice(path.as_os_str().as_encoded_bytes());
            entry.push(0);
            let mut cmd = self.write_command();
            cmd.args(["update-index", "-z", "--index-info"]);
            let out = run_with_stdin(
                &mut cmd,
                &entry,
                tr("更新子模块冲突索引", "Update submodule conflict index"),
            )?;
            if !out.status.success() {
                return Err(operation_failure(
                    &if is_zh() {
                        format!("无法采用{label}子模块")
                    } else {
                        format!("Could not use the {label} submodule")
                    },
                    &out,
                ));
            }
            return Ok(());
        }
        Err(operation_failure(
            &if is_zh() {
                format!("无法采用并暂存{label}")
            } else {
                format!("Could not use and stage the {label}")
            },
            &checkout_out,
        ))
    }

    fn merge_both_hunks(
        &self,
        base: &[u8],
        yours: &[u8],
        theirs: &[u8],
        yours_first: bool,
    ) -> Result<Vec<u8>, String> {
        let root = &self.worktree.root;
        let tmp = if cfg!(windows) && crate::wsl::is_wsl_path(root) {
            tempfile::tempdir_in(&self.identity.git_dir)
        } else {
            tempfile::tempdir()
        }
        .map_err(|e| {
            if is_zh() {
                format!("无法创建合并临时目录（{e}）")
            } else {
                format!("Could not create the temporary merge folder ({e})")
            }
        })?;
        let base_p = tmp.path().join("base");
        let yours_p = tmp.path().join("yours");
        let theirs_p = tmp.path().join("theirs");
        fs::write(&base_p, base).map_err(|e| {
            if is_zh() {
                format!("无法写入合并基准文件（{e}）")
            } else {
                format!("Could not write the merge base file ({e})")
            }
        })?;
        fs::write(&yours_p, yours).map_err(|e| {
            if is_zh() {
                format!("无法写入合并本地文件（{e}）")
            } else {
                format!("Could not write the local merge file ({e})")
            }
        })?;
        fs::write(&theirs_p, theirs).map_err(|e| {
            if is_zh() {
                format!("无法写入合并传入文件（{e}）")
            } else {
                format!("Could not write the incoming merge file ({e})")
            }
        })?;

        const OURS_MARK: &[u8] = b"<<<<<<< __GITHALO_CONFLICT_OURS__";
        const BASE_MARK: &[u8] = b"||||||| __GITHALO_CONFLICT_BASE__";
        const SEP_MARK: &[u8] = b"=======";
        const THEIRS_MARK: &[u8] = b">>>>>>> __GITHALO_CONFLICT_THEIRS__";

        let out = run(self
            .command()
            .args([
                "-c",
                "merge.conflictStyle=merge",
                "merge-file",
                "-p",
                "-L",
                "__GITHALO_CONFLICT_OURS__",
                "-L",
                "__GITHALO_CONFLICT_BASE__",
                "-L",
                "__GITHALO_CONFLICT_THEIRS__",
            ])
            .arg(crate::platform::git_path_for(root, &yours_p))
            .arg(crate::platform::git_path_for(root, &base_p))
            .arg(crate::platform::git_path_for(root, &theirs_p)))?;
        // `git merge-file` exits 0 on clean merge and 1..=127 on conflict count; >127 or negative is error.
        let code = out.status.code().unwrap_or(-1);
        if !(0..=127).contains(&code) {
            return Err(operation_failure(
                tr(
                    "无法执行三方冲突块合并",
                    "Could not run the three-way hunk merge",
                ),
                &out,
            ));
        }

        let mut merged = Vec::with_capacity(out.stdout.len());
        let mut ours_buf = Vec::new();
        let mut theirs_buf = Vec::new();
        #[derive(Clone, Copy)]
        enum State {
            Normal,
            InOurs,
            InBase,
            InTheirs,
        }
        let mut state = State::Normal;
        for raw_line in out.stdout.split_inclusive(|&b| b == b'\n') {
            let trimmed = raw_line
                .strip_suffix(b"\n")
                .unwrap_or(raw_line)
                .strip_suffix(b"\r")
                .unwrap_or(raw_line.strip_suffix(b"\n").unwrap_or(raw_line));
            match state {
                State::Normal => {
                    if trimmed == OURS_MARK {
                        ours_buf.clear();
                        theirs_buf.clear();
                        state = State::InOurs;
                    } else {
                        merged.extend_from_slice(raw_line);
                    }
                }
                State::InOurs => {
                    if trimmed == BASE_MARK {
                        state = State::InBase;
                    } else if trimmed == SEP_MARK {
                        state = State::InTheirs;
                    } else {
                        ours_buf.extend_from_slice(raw_line);
                    }
                }
                State::InBase => {
                    if trimmed == SEP_MARK {
                        state = State::InTheirs;
                    }
                }
                State::InTheirs => {
                    if trimmed == THEIRS_MARK {
                        let (first, second) = if yours_first {
                            (&ours_buf, &theirs_buf)
                        } else {
                            (&theirs_buf, &ours_buf)
                        };
                        merged.extend_from_slice(first);
                        if !first.is_empty() && !first.ends_with(b"\n") && !second.is_empty() {
                            merged.push(b'\n');
                        }
                        merged.extend_from_slice(second);
                        ours_buf.clear();
                        theirs_buf.clear();
                        state = State::Normal;
                    } else {
                        theirs_buf.extend_from_slice(raw_line);
                    }
                }
            }
        }
        Ok(merged)
    }

    fn read_blob_raw(&self, oid: &str) -> Result<Vec<u8>, String> {
        checked(
            self.command().args(["cat-file", "blob", oid]),
            tr("无法读取 Git 对象内容", "Could not read the Git object"),
        )
    }

    fn read_blob_preview(&self, mode: &str, oid: &str) -> Result<ConflictSide, String> {
        if mode == "160000" {
            return Ok(ConflictSide {
                oid: oid.to_owned(),
                content: if is_zh() {
                    format!("（子模块提交：{oid}）")
                } else {
                    format!("(submodule commit: {oid})")
                },
                binary: false,
                truncated: false,
            });
        }
        let mut child = self
            .command()
            .args(["cat-file", "blob", oid])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .git_spawn()
            .map_err(|e| {
                if is_zh() {
                    format!("无法读取 Git 对象内容（{e}）")
                } else {
                    format!("Could not read the Git object ({e})")
                }
            })?;
        let mut buf = Vec::new();
        let cap = (MAX_PREVIEW_BYTES as u64).saturating_add(1);
        if let Some(stdout) = child.stdout.take() {
            stdout.take(cap).read_to_end(&mut buf).map_err(|e| {
                if is_zh() {
                    format!("无法读取 Git 对象内容（{e}）")
                } else {
                    format!("Could not read the Git object ({e})")
                }
            })?;
        }
        let truncated = buf.len() > MAX_PREVIEW_BYTES;
        if truncated {
            buf.truncate(MAX_PREVIEW_BYTES);
            let _ = child.kill();
        }
        let mut stderr = Vec::new();
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_end(&mut stderr);
        }
        let status = child.wait().map_err(|e| {
            if is_zh() {
                format!("等待读取 Git 对象失败（{e}）")
            } else {
                format!("Failed while waiting for the Git object ({e})")
            }
        })?;
        if !truncated && !status.success() {
            let msg = String::from_utf8_lossy(&stderr);
            return Err(if is_zh() {
                format!("无法读取 Git 对象内容（{}）", msg.trim())
            } else {
                format!("Could not read the Git object ({})", msg.trim())
            });
        }
        let binary = buf.contains(&0) || (!truncated && std::str::from_utf8(&buf).is_err());
        if binary {
            return Ok(ConflictSide {
                oid: oid.to_owned(),
                content: tr(
                    "（二进制文件内容，请直接选择采用哪一侧）",
                    "(binary file content, choose which side to use)",
                )
                .to_owned(),
                binary: true,
                truncated: false,
            });
        }
        let mut content = String::from_utf8_lossy(&buf).into_owned();
        if truncated {
            content.push_str(tr(
                "\n… 内容较大，仅预览前 256 KiB …",
                "\n… Large content, showing only the first 256 KiB …",
            ));
        }
        Ok(ConflictSide {
            oid: oid.to_owned(),
            content,
            binary: false,
            truncated,
        })
    }

    fn path_exists_in_tree(&self, commit_oid: &str, path: &Path) -> Result<bool, String> {
        let output = checked(
            self.command()
                .args(["ls-tree", "-z", commit_oid, "--"])
                .arg(path),
            tr("无法检查 HEAD 中的文件", "Could not check the file in HEAD"),
        )?;
        Ok(!output.is_empty())
    }
}

#[derive(Clone, Copy)]
pub enum BlockChoice {
    Current,
    Incoming,
    Both,
}

fn marker(line: &str) -> Option<(u8, usize)> {
    let text = line.trim_end_matches(['\r', '\n']).as_bytes();
    let ch = *text.first()?;
    if !matches!(ch, b'<' | b'|' | b'=' | b'>') {
        return None;
    }
    let n = text.iter().take_while(|&&b| b == ch).count();
    (n >= 7 && (text.len() == n || (ch != b'=' && text[n].is_ascii_whitespace())))
        .then_some((ch, n))
}

pub fn unresolved_blocks(text: &str) -> usize {
    let starts = text
        .lines()
        .filter(|l| matches!(marker(l), Some((b'<', _))))
        .count();
    let ends = text
        .lines()
        .filter(|l| matches!(marker(l), Some((b'>', _))))
        .count();
    starts.max(ends)
}

/// Replace exactly the first complete marker block, preserving all surrounding text and line endings.
pub fn choose_next_block(text: &str, choice: BlockChoice) -> Option<String> {
    let mut start = None;
    let mut ours_end = None;
    let mut theirs_start = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let after = at + line.len();
        if let Some((ch, n)) = marker(line) {
            match (ch, start) {
                (b'<', None) => start = Some((at, after, n)),
                (b'<', Some(_)) => return None,
                (b'|', Some((_, _, width)))
                    if width == n && ours_end.is_none() && theirs_start.is_none() =>
                {
                    ours_end = Some(at)
                }
                (b'=', Some((_, _, width))) if width == n && theirs_start.is_none() => {
                    ours_end.get_or_insert(at);
                    theirs_start = Some(after);
                }
                (b'>', Some((open, ours, width))) if width == n => {
                    let (end, incoming) = (ours_end?, theirs_start?);
                    let mut out = String::with_capacity(text.len());
                    out.push_str(&text[..open]);
                    if matches!(choice, BlockChoice::Current | BlockChoice::Both) {
                        out.push_str(&text[ours..end]);
                    }
                    if matches!(choice, BlockChoice::Incoming | BlockChoice::Both) {
                        out.push_str(&text[incoming..at]);
                    }
                    out.push_str(&text[after..]);
                    return Some(out);
                }
                _ => {}
            }
        }
        at = after;
    }
    None
}

fn concat_both_bytes(yours: &[u8], theirs: &[u8], yours_first: bool) -> Vec<u8> {
    let (first, second) = if yours_first {
        (yours, theirs)
    } else {
        (theirs, yours)
    };
    let mut combined = first.to_vec();
    if !combined.is_empty() && !combined.ends_with(b"\n") && !second.is_empty() {
        combined.push(b'\n');
    }
    combined.extend_from_slice(second);
    combined
}

fn read_file_bounded(path: &Path, max_bytes: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    let cap = (max_bytes as u64).saturating_add(1);
    file.take(cap).read_to_end(&mut buf)?;
    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }
    Ok((buf, truncated))
}

fn run_with_stdin(cmd: &mut Command, input: &[u8], label: &str) -> Result<Output, String> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .git_spawn()
        .map_err(|e| {
            if is_zh() {
                format!("无法启动 {label}（{e}）")
            } else {
                format!("Could not start {label} ({e})")
            }
        })?;
    let mut stdin = child.stdin.take();
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            if let Some(mut s) = stdin.take() {
                let _ = s.write_all(input);
            }
        });
        let err_reader = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut e) = stderr_pipe.take() {
                let _ = e.read_to_end(&mut buf);
            }
            buf
        });
        if let Some(mut out) = stdout_pipe.take() {
            let _ = out.read_to_end(&mut stdout);
        }
        let _ = writer.join();
        stderr = err_reader.join().unwrap_or_default();
    });
    let status = child.wait().map_err(|e| {
        if is_zh() {
            format!("等待 {label} 失败（{e}）")
        } else {
            format!("Failed while waiting for {label} ({e})")
        }
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn verify_relative_path(root: &Path, path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err(tr("文件路径为空", "The file path is empty").into());
    }
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if part.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return Err(tr(
                        "不允许操作 .git 目录下的文件",
                        "Changing files inside .git is not allowed",
                    )
                    .into());
                }
            }
            _ => {
                return Err(tr(
                    "文件路径必须位于工作树内",
                    "The file path must be inside the worktree",
                )
                .into());
            }
        }
    }
    if let Ok(root_real) = fs::canonicalize(root) {
        let full = root_real.join(path);
        let mut probe = full.parent().unwrap_or(root_real.as_path());
        while !probe.exists() {
            let Some(parent) = probe.parent() else {
                break;
            };
            probe = parent;
        }
        if let Ok(ancestor_real) = fs::canonicalize(probe)
            && !ancestor_real.starts_with(&root_real)
        {
            return Err(tr(
                "文件路径通过符号链接超出了工作树范围",
                "The file path leaves the worktree through a symlink",
            )
            .into());
        }
    }
    Ok(())
}

fn write_file_bytes(full: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(full)
        && meta.file_type().is_symlink()
    {
        return Err(tr(
            "不允许直接覆写符号链接目标文件",
            "Writing directly over a symlink target is not allowed",
        )
        .into());
    }
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            if is_zh() {
                format!("无法创建目录 {}（{e}）", parent.display())
            } else {
                format!("Could not create the folder {} ({e})", parent.display())
            }
        })?;
    }
    fs::write(full, bytes).map_err(|e| {
        if is_zh() {
            format!("无法写入文件 {}（{e}）", full.display())
        } else {
            format!("Could not write the file {} ({e})", full.display())
        }
    })
}

/// 有界读取文件并有序检测标准三方冲突标记（最大扫描 4 MiB，跳过二进制文件）。
pub(crate) fn has_conflict_markers_file(path: &Path) -> Result<bool, String> {
    const MAX_SCAN: usize = 4 * 1024 * 1024;
    let (bytes, _) = read_file_bounded(path, MAX_SCAN).map_err(|e| {
        if is_zh() {
            format!("无法读取文件 {}（{e}）", path.display())
        } else {
            format!("Could not read the file {} ({e})", path.display())
        }
    })?;
    Ok(has_conflict_markers_bytes(&bytes))
}

fn has_conflict_markers_bytes(bytes: &[u8]) -> bool {
    const MAX_SCAN: usize = 4 * 1024 * 1024;
    let slice = &bytes[..bytes.len().min(MAX_SCAN)];
    if slice[..slice.len().min(8192)].contains(&0) {
        return false;
    }
    let mut stage = 0u8;
    for line in slice.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"<<<<<<< ") || line == b"<<<<<<<" {
            stage = 1;
        } else if stage == 1 && line == b"=======" {
            stage = 2;
        } else if stage == 2 && (line.starts_with(b">>>>>>> ") || line == b">>>>>>>") {
            return true;
        }
    }
    false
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stdout = stdout.trim();
    if !stdout.is_empty() {
        return if is_zh() {
            format!("{task}（{stdout}）")
        } else {
            format!("{task} ({stdout})")
        };
    }
    if is_zh() {
        format!("{task}（{}）", output.status)
    } else {
        format!("{task} ({})", output.status)
    }
}

#[cfg(test)]
mod manual_block_tests {
    use super::*;
    #[test]
    fn resolve_one_diff3_block_without_duplicating_common_lines_or_changing_crlf() {
        let second = "<<<<<<< local\nx\n=======\ny\n>>>>>>> remote\n";
        let text = format!(
            "shared\r\n<<<<<<< local\r\nours\r\n||||||| base\r\nbase\r\n=======\r\ntheirs\r\n>>>>>>> remote\r\nafter\r\n{second}"
        );
        assert_eq!(unresolved_blocks(&text), 2);
        let first = choose_next_block(&text, BlockChoice::Incoming).unwrap();
        assert_eq!(first, format!("shared\r\ntheirs\r\nafter\r\n{second}"));
        let result = choose_next_block(&first, BlockChoice::Both).unwrap();
        assert_eq!(result, "shared\r\ntheirs\r\nafter\r\nx\ny\n");
        assert_eq!(unresolved_blocks(&result), 0);
        assert!(choose_next_block("<<<<<<< local\nours\n", BlockChoice::Current).is_none());
    }
}
