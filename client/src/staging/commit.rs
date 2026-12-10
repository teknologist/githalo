use super::{
    ChangeDiff, ChangeKind, ChangesHead, ChangesSnapshot, DiffSide, Entries, Entry, FileChange,
    Repo, check_changed_paths, check_head, checked, checked_input, command_error, copy_index_file,
    io_error, line, nul_records, object_id, os_bytes, patch, path_bytes, run, single_entry,
    stale_checkout, stale_diff, stale_index,
};
use crate::{
    i18n::{is_zh, tr},
    worktree::WorktreeTarget,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommitOptions {
    pub sign_off: bool,
    pub no_verify: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitScope {
    AllStaged,
    Selected(Vec<CommitSelection>),
    CheckedPaths {
        /// 本次提交包含工作区最新完整内容（覆盖未跟踪、未暂存修改/删除、已暂存+工作区再修改、已暂存重命名等）
        include_full: Vec<PathBuf>,
        /// 仅提交当前 Git Index 中已暂存的变更（用于合并列表中半选 Partial 状态的文件）
        include_staged_only: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommitSelection {
    File(ChangeDiff),
    Hunks {
        diff: ChangeDiff,
        hunk_ids: Vec<usize>,
    },
}

impl CommitSelection {
    fn diff(&self) -> &ChangeDiff {
        match self {
            Self::File(diff) | Self::Hunks { diff, .. } => diff,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommitPreview {
    pub worktree: WorktreeTarget,
    pub head: ChangesHead,
    pub files: Vec<FileChange>,
    pub text: String,
    snapshot: ChangesSnapshot,
    scope: CommitScope,
    expected_tree: String,
    expected_index: Entries,
    expected_remaining: Entries,
}

pub fn prepare_commit(
    worktree: &WorktreeTarget,
    snapshot: &ChangesSnapshot,
    scope: CommitScope,
) -> Result<CommitPreview, String> {
    let repo = Repo::open(worktree)?;
    if worktree != &snapshot.worktree {
        return Err(stale_checkout().into());
    }
    repo.verify_identity(&snapshot.identity)?;
    repo.ensure_ordinary_commit()?;
    let scratch = repo.scratch()?;
    let plan = repo.commit_plan(scratch.path(), snapshot, &scope)?;
    let (files, text) = repo.describe_commit(&snapshot.head, &plan.tree)?;
    repo.check_head(&snapshot.head)?;
    if repo.entries(None)? != plan.original {
        return Err(stale_index().into());
    }
    Ok(CommitPreview {
        worktree: worktree.clone(),
        head: snapshot.head.clone(),
        files,
        text,
        snapshot: snapshot.clone(),
        scope,
        expected_tree: plan.tree,
        expected_index: plan.original,
        expected_remaining: plan.remaining_entries,
    })
}

pub fn commit(
    worktree: &WorktreeTarget,
    preview: &CommitPreview,
    message: &str,
) -> Result<String, String> {
    commit_with_options(worktree, preview, message, CommitOptions::default())
}

pub fn quick_commit_staged(
    worktree: &WorktreeTarget,
    snapshot: &ChangesSnapshot,
    message: &str,
    options: CommitOptions,
) -> Result<String, String> {
    quick_commit_scope(worktree, snapshot, CommitScope::AllStaged, message, options)
}

/// 按指定提交范围原子提交工作区变更（支持全量已暂存、差异块或合并列表勾选路径）。
pub fn quick_commit_scope(
    worktree: &WorktreeTarget,
    snapshot: &ChangesSnapshot,
    scope: CommitScope,
    message: &str,
    options: CommitOptions,
) -> Result<String, String> {
    let preview = prepare_commit(worktree, snapshot, scope)?;
    commit_with_options(worktree, &preview, message, options)
}

/// 使用指定提交范围原子 Amend 最近一次提交，同时保留未勾选的原有暂存区内容。
pub fn amend_with_scope(
    worktree: &WorktreeTarget,
    snapshot: &ChangesSnapshot,
    expected_head_oid: &str,
    scope: CommitScope,
    message: &str,
    options: CommitOptions,
) -> Result<String, String> {
    if message.trim().is_empty() || message.contains('\0') {
        return Err(tr("请输入有效的提交信息", "Enter a valid commit message").into());
    }
    if snapshot.head.oid.as_deref() != Some(expected_head_oid) {
        return Err(stale_checkout().into());
    }
    let repo = Repo::open(worktree)?;
    if worktree != &snapshot.worktree {
        return Err(stale_checkout().into());
    }
    repo.verify_identity(&snapshot.identity)?;
    let mut lock = repo.lock_index()?;
    repo.ensure_ordinary_commit()?;
    let scratch = repo.scratch()?;
    let plan = repo.amend_plan(scratch.path(), snapshot, &scope)?;
    lock.prepare(&plan.remaining)?;
    repo.verify_current(&snapshot.head)?;

    let mut command = repo.command(Some(&plan.commit_index));
    command.args(["commit", "--amend", "--file=-"]);
    if options.sign_off {
        command.arg("--signoff");
    }
    if options.no_verify {
        command.arg("--no-verify");
    }
    checked_input(
        &mut command,
        message.as_bytes(),
        tr("Amend 提交失败", "Amend failed"),
    )?;

    let updated_head = repo.head()?;
    let Some(oid) = updated_head
        .oid
        .clone()
        .filter(|_| updated_head.branch_ref == snapshot.head.branch_ref)
    else {
        let kept = scratch.keep();
        let kept = kept.display();
        return Err(if is_zh() {
            format!("Amend 提交结果待核对，请刷新后检查 HEAD。已保留恢复数据 {kept}")
        } else {
            format!(
                "The amend result needs checking. Refresh and check HEAD. Recovery data was kept at {kept}"
            )
        });
    };

    let publication = repo
        .verify_current(&updated_head)
        .and_then(|()| lock.refresh(&plan.remaining))
        .and_then(|()| lock.publish());
    if let Err(error) = publication {
        let _ = scratch.keep();
        let remaining = plan.remaining.display();
        return Err(if is_zh() {
            format!(
                "Amend 提交 {oid} 已创建，实际暂存区更新失败。保留待恢复索引 {remaining}（{error}）"
            )
        } else {
            format!(
                "Amend commit {oid} was created, but updating the real index failed. The index to recover was kept at {remaining} ({error})"
            )
        });
    }
    Ok(oid)
}

pub fn commit_with_options(
    worktree: &WorktreeTarget,
    preview: &CommitPreview,
    message: &str,
    options: CommitOptions,
) -> Result<String, String> {
    if message.trim().is_empty() || message.contains('\0') {
        return Err(tr("请输入有效的提交信息", "Enter a valid commit message").into());
    }
    let repo = Repo::open(worktree)?;
    if worktree != &preview.worktree || worktree != &preview.snapshot.worktree {
        return Err(stale_checkout().into());
    }
    repo.verify_identity(&preview.snapshot.identity)?;
    check_head(&preview.snapshot.head, &preview.head)?;
    let mut lock = repo.lock_index()?;
    repo.ensure_ordinary_commit()?;
    let scratch = repo.scratch()?;
    let plan = repo.commit_plan(scratch.path(), &preview.snapshot, &preview.scope)?;
    if plan.original != preview.expected_index
        || plan.tree != preview.expected_tree
        || plan.remaining_entries != preview.expected_remaining
    {
        return Err(stale_index().into());
    }
    // Finish all index I/O that can be done before creating the commit.
    lock.prepare(&plan.remaining)?;

    repo.verify_current(&preview.head)?;
    let mut command = repo.command(Some(&plan.commit_index));
    let guard = repo.guard_commit(&mut command, scratch.path(), &preview.head, &plan)?;
    command.args(["commit", "--file=-"]);
    if options.sign_off {
        command.arg("--signoff");
    }
    if options.no_verify {
        command.arg("--no-verify");
    }
    let outcome = checked_input(
        &mut command,
        message.as_bytes(),
        tr("提交失败", "Commit failed"),
    );
    let oid = match repo.committed_oid(&guard, &preview.head) {
        Ok(Some(oid)) => oid,
        Ok(None) if let Err(error) = outcome => return Err(error),
        result => {
            let detail = match result {
                Err(reason) => reason,
                _ => tr(
                    "Git 没有返回可验证的已提交引用",
                    "Git did not return a verifiable committed ref",
                )
                .into(),
            };
            let kept = scratch.keep();
            let kept = kept.display();
            return Err(if is_zh() {
                format!("提交结果待核对，请刷新后检查 HEAD。已保留恢复数据 {kept}（{detail}）")
            } else {
                format!(
                    "The commit result needs checking. Refresh and check HEAD. Recovery data was kept at {kept} ({detail})"
                )
            });
        }
    };

    let updated_head = ChangesHead {
        branch_ref: preview.head.branch_ref.clone(),
        oid: Some(oid.clone()),
    };
    let publication = repo
        .verify_current(&updated_head)
        .and_then(|()| lock.refresh(&plan.remaining))
        .and_then(|()| lock.publish());
    if let Err(error) = publication {
        let _ = scratch.keep();
        let remaining = plan.remaining.display();
        return Err(if is_zh() {
            format!("提交 {oid} 已创建，实际暂存区更新失败。保留待恢复索引 {remaining}（{error}）")
        } else {
            format!(
                "Commit {oid} was created, but updating the real index failed. The index to recover was kept at {remaining} ({error})"
            )
        });
    }
    match outcome {
        Ok(_) => Ok(oid),
        Err(error) => Err(if is_zh() {
            format!("提交 {oid} 已创建，Git 在提交后报告错误。{error}")
        } else {
            format!("Commit {oid} was created, but Git reported an error afterwards. {error}")
        }),
    }
}

struct CommitGuard {
    prepared: PathBuf,
    committed: PathBuf,
}

struct CommitPlan {
    tree: String,
    original: Entries,
    commit_index: PathBuf,
    remaining: PathBuf,
    remaining_entries: Entries,
}

impl Repo<'_> {
    fn ensure_ordinary_commit(&self) -> Result<(), String> {
        for marker in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge",
            "rebase-apply",
            "sequencer",
        ] {
            match fs::symlink_metadata(self.identity.git_dir.join(marker)) {
                Ok(_) => {
                    return Err(tr(
                        "当前有进行中的 Git 操作，请先完成该操作再提交",
                        "A Git operation is in progress. Finish it before committing",
                    )
                    .into());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(io_error(error)),
            }
        }
        Ok(())
    }

    fn commit_plan(
        &self,
        scratch: &Path,
        snapshot: &ChangesSnapshot,
        scope: &CommitScope,
    ) -> Result<CommitPlan, String> {
        self.commit_plan_with_mode(scratch, snapshot, scope, false)
    }

    fn amend_plan(
        &self,
        scratch: &Path,
        snapshot: &ChangesSnapshot,
        scope: &CommitScope,
    ) -> Result<CommitPlan, String> {
        self.commit_plan_with_mode(scratch, snapshot, scope, true)
    }

    fn commit_plan_with_mode(
        &self,
        scratch: &Path,
        snapshot: &ChangesSnapshot,
        scope: &CommitScope,
        allow_empty: bool,
    ) -> Result<CommitPlan, String> {
        let baseline = scratch.join("baseline");
        self.copy_index(&baseline)?;
        let current = self.changes(Some(&baseline))?;
        check_head(&snapshot.head, &current.head)?;
        if current.staged_records != snapshot.staged_records {
            return Err(stale_index().into());
        }
        if current
            .unstaged
            .iter()
            .any(|file| matches!(file.kind, ChangeKind::Conflicted(_)))
        {
            return Err(tr(
                "暂存区仍有未解决的冲突",
                "The index still has unresolved conflicts",
            )
            .into());
        }
        let original = self.entries(Some(&baseline))?;
        let plan = match scope {
            CommitScope::AllStaged => CommitPlan {
                tree: self.write_tree(&baseline)?,
                remaining_entries: original.clone(),
                original,
                commit_index: baseline.clone(),
                remaining: baseline,
            },
            CommitScope::Selected(selections) => {
                self.selected_plan(scratch, &baseline, &current, original, selections)?
            }
            CommitScope::CheckedPaths {
                include_full,
                include_staged_only,
            } => self.checked_paths_plan(
                scratch,
                &baseline,
                &current,
                original,
                include_full,
                include_staged_only,
                allow_empty,
            )?,
        };
        self.check_head(&snapshot.head)?;
        Ok(plan)
    }

    #[allow(clippy::too_many_arguments)]
    fn checked_paths_plan(
        &self,
        scratch: &Path,
        baseline: &Path,
        current: &ChangesSnapshot,
        original: Entries,
        include_full: &[PathBuf],
        include_staged_only: &[PathBuf],
        allow_empty: bool,
    ) -> Result<CommitPlan, String> {
        let full_set: BTreeSet<&Path> = include_full.iter().map(PathBuf::as_path).collect();
        let staged_only_set: BTreeSet<&Path> =
            include_staged_only.iter().map(PathBuf::as_path).collect();
        if full_set.iter().any(|path| staged_only_set.contains(path)) {
            return Err(tr(
                "同一文件不能同时全量提交与局部提交",
                "A file cannot be committed both fully and partially",
            )
            .into());
        }
        if !allow_empty && full_set.is_empty() && staged_only_set.is_empty() {
            return Err(tr("请选择要提交的文件", "Select the files to commit").into());
        }

        let staged_map: BTreeMap<&Path, &FileChange> = current
            .staged
            .iter()
            .map(|file| (file.path.as_path(), file))
            .collect();
        let unstaged_map: BTreeMap<&Path, &FileChange> = current
            .unstaged
            .iter()
            .map(|file| (file.path.as_path(), file))
            .collect();

        for &path in &staged_only_set {
            let Some(file) = staged_map.get(path) else {
                return Err(stale_index().into());
            };
            if matches!(file.kind, ChangeKind::Conflicted(_))
                || unstaged_map
                    .get(path)
                    .is_some_and(|u| matches!(u.kind, ChangeKind::Conflicted(_)))
            {
                return Err(tr("请先解决文件冲突", "Resolve the file conflict first").into());
            }
        }
        for &path in &full_set {
            let staged_hit = staged_map.get(path);
            let unstaged_hit = unstaged_map.get(path);
            if staged_hit.is_none() && unstaged_hit.is_none() {
                return Err(stale_diff().into());
            }
            if staged_hit.is_some_and(|f| matches!(f.kind, ChangeKind::Conflicted(_)))
                || unstaged_hit.is_some_and(|f| matches!(f.kind, ChangeKind::Conflicted(_)))
            {
                return Err(tr("请先解决文件冲突", "Resolve the file conflict first").into());
            }
        }

        let commit_index = scratch.join("commit-index");
        self.read_tree(&commit_index, current.head.oid.as_deref())?;
        let remaining = scratch.join("remaining-index");
        if baseline.exists() {
            copy_index_file(baseline, &remaining)?;
        } else {
            self.read_tree(&remaining, None)?;
        }

        if full_set.is_empty() && staged_only_set.is_empty() {
            return Ok(CommitPlan {
                tree: self.write_tree(&commit_index)?,
                commit_index,
                remaining,
                remaining_entries: original.clone(),
                original,
            });
        }

        let mut staged_copy_paths: BTreeSet<&Path> = BTreeSet::new();
        let mut committed_op_paths: BTreeSet<PathBuf> = BTreeSet::new();
        for &path in staged_only_set.iter().chain(full_set.iter()) {
            if let Some(staged_file) = staged_map.get(path) {
                for op_path in staged_file.operation_paths() {
                    staged_copy_paths.insert(op_path);
                    committed_op_paths.insert(op_path.to_path_buf());
                }
            }
        }
        self.set_paths(&commit_index, &original, &staged_copy_paths)?;

        let mut unstaged_files: Vec<&FileChange> = full_set
            .iter()
            .filter_map(|path| unstaged_map.get(path).copied())
            .collect();
        // 先执行删除以腾出路径空间，防止工作区文件与目录互相替换时产生索引冲突
        unstaged_files.sort_by_key(|file| !matches!(file.kind, ChangeKind::Deleted));
        for file in unstaged_files {
            self.stage_file(&commit_index, file)?;
            for op_path in file.operation_paths() {
                committed_op_paths.insert(op_path.to_path_buf());
            }
        }

        let commit_entries = self.entries(Some(&commit_index))?;
        let committed_refs: BTreeSet<&Path> =
            committed_op_paths.iter().map(PathBuf::as_path).collect();
        self.set_paths(&remaining, &commit_entries, &committed_refs)?;
        let remaining_entries = self.entries(Some(&remaining))?;

        Ok(CommitPlan {
            tree: self.write_tree(&commit_index)?,
            commit_index,
            remaining,
            original,
            remaining_entries,
        })
    }

    fn selected_plan(
        &self,
        scratch: &Path,
        baseline: &Path,
        current: &ChangesSnapshot,
        original: Entries,
        selections: &[CommitSelection],
    ) -> Result<CommitPlan, String> {
        if selections.is_empty() {
            return Err(tr(
                "请选择要提交的文件或变更块",
                "Select the files or hunks to commit",
            )
            .into());
        }
        let commit_index = scratch.join("commit-index");
        self.read_tree(&commit_index, current.head.oid.as_deref())?;
        let mut seen = BTreeSet::new();
        for selection in selections {
            let shown = selection.diff();
            for path in shown.file.operation_paths() {
                if !seen.insert((shown.side, path)) {
                    return Err(tr("同一侧的文件重复选择，请合并变更块后重试", "The same side of a file was selected more than once. Merge the hunks and try again").into());
                }
            }
            self.confirm_diff(self.worktree, Some(baseline), current, shown)?;
            if matches!(shown.file.kind, ChangeKind::Conflicted(_)) {
                return Err(tr("请先解决文件冲突", "Resolve the file conflict first").into());
            }
        }
        let remaining = scratch.join("remaining-index");
        if baseline.exists() {
            copy_index_file(baseline, &remaining)?;
        } else {
            self.read_tree(&remaining, None)?;
        }
        let mut remaining_entries = original.clone();
        let mut staged_files = BTreeSet::new();
        let mut staged_hunks = Vec::new();
        let mut unstaged = Vec::new();
        for selection in selections {
            if selection.diff().side == DiffSide::Unstaged {
                unstaged.push(selection);
                continue;
            }
            match selection {
                CommitSelection::File(diff) => staged_files.extend(diff.file.operation_paths()),
                CommitSelection::Hunks { diff, hunk_ids } => staged_hunks.push((diff, hunk_ids)),
            }
        }
        self.set_paths(&commit_index, &original, &staged_files)?;
        for (diff, hunk_ids) in staged_hunks {
            self.apply_hunks(&commit_index, diff, hunk_ids, false)?;
        }
        // Moving a file out of the way can make room for a selected directory entry.
        unstaged
            .sort_by_key(|selection| !matches!(selection.diff().file.kind, ChangeKind::Deleted));
        for selection in unstaged {
            let shown = selection.diff();
            match selection {
                CommitSelection::File(diff) => self.stage_file(&remaining, &diff.file)?,
                CommitSelection::Hunks { diff, hunk_ids } => {
                    self.apply_hunks(&remaining, diff, hunk_ids, false)?
                }
            }
            let after = self.entries(Some(&remaining))?;
            check_changed_paths(&remaining_entries, &after, shown.file.operation_paths())?;
            if after == remaining_entries {
                return Err(tr(
                    "选中的工作区差异未产生索引变更",
                    "The selected worktree diff makes no index change",
                )
                .into());
            }
            self.apply_unstaged_selection(&commit_index, &shown.file, &remaining_entries, &after)?;
            remaining_entries = after;
        }
        // Selected worktree files can be saved by an editor while the plan is being built.
        for selection in selections
            .iter()
            .filter(|selection| selection.diff().side == DiffSide::Unstaged)
        {
            self.confirm_diff(self.worktree, Some(baseline), current, selection.diff())?;
        }
        Ok(CommitPlan {
            tree: self.write_tree(&commit_index)?,
            commit_index,
            remaining,
            original,
            remaining_entries,
        })
    }

    fn apply_unstaged_selection(
        &self,
        commit_index: &Path,
        file: &FileChange,
        previous: &Entries,
        after: &Entries,
    ) -> Result<(), String> {
        let paths: BTreeSet<_> = file.operation_paths().collect();
        let selected = self.entries(Some(commit_index))?;
        if paths.iter().all(|path| {
            let prior = previous
                .get(*path)
                .filter(|entries| !entries.iter().any(|entry| entry.intent_to_add));
            selected.get(*path) == prior
        }) {
            return self.set_paths(commit_index, after, &paths);
        }

        let overlap = || {
            let path = file.path.display();
            if is_zh() {
                format!("文件 {path} 的所选工作区差异无法与剩余暂存改动安全分开")
            } else {
                format!(
                    "The selected worktree diff of file {path} cannot be safely separated from the remaining staged changes"
                )
            }
        };
        if paths.len() != 1 || !matches!(file.kind, ChangeKind::Modified) {
            return Err(overlap());
        }
        let path = &file.path;
        let base = single_entry(previous, path).ok_or_else(overlap)?;
        let ours = single_entry(&selected, path).ok_or_else(overlap)?;
        let theirs = single_entry(after, path).ok_or_else(overlap)?;
        if !matches!(base.mode.as_str(), "100644" | "100755")
            || base.mode != ours.mode
            || base.mode != theirs.mode
        {
            return Err(overlap());
        }
        let combined = self
            .merge_blobs(&ours.oid, &base.oid, &theirs.oid)?
            .ok_or_else(overlap)?;
        let combined_oid = self.hash_blob(&combined)?;
        // Reapply the unselected staged edits in the opposite direction. A clean
        // merge alone can silently coalesce equal overlapping changes.
        let restored = self
            .merge_blobs(&combined_oid, &ours.oid, &base.oid)?
            .ok_or_else(overlap)?;
        if combined_oid == ours.oid || self.hash_blob(&restored)? != theirs.oid {
            return Err(overlap());
        }
        let result = Entries::from([(
            file.path.clone(),
            vec![Entry {
                mode: base.mode.clone(),
                oid: combined_oid,
                stage: 0,
                intent_to_add: false,
            }],
        )]);
        self.set_paths(commit_index, &result, &paths)
    }

    fn read_tree(&self, index: &Path, tree: Option<&str>) -> Result<(), String> {
        checked(
            self.command(Some(index))
                .args(["read-tree", tree.unwrap_or("--empty")]),
            tr(
                "无法初始化提交索引",
                "Could not initialize the commit index",
            ),
        )?;
        Ok(())
    }

    fn write_tree(&self, index: &Path) -> Result<String, String> {
        let output = checked(
            self.command(Some(index)).arg("write-tree"),
            tr("无法读取提交树", "Could not read the commit tree"),
        )?;
        object_id(line(&output)?)
    }

    fn hash_blob(&self, contents: &[u8]) -> Result<String, String> {
        let output = checked_input(
            self.command(None).args(["hash-object", "-w", "--stdin"]),
            contents,
            tr(
                "无法写入所选 Git 内容",
                "Could not write the selected Git content",
            ),
        )?;
        object_id(line(&output)?)
    }

    fn merge_blobs(&self, ours: &str, base: &str, theirs: &str) -> Result<Option<Vec<u8>>, String> {
        let output = run(self.command(None).args([
            "merge-file",
            "--stdout",
            "--object-id",
            "--diff-algorithm=myers",
            ours,
            base,
            theirs,
        ]))?;
        match output.status.code() {
            Some(0) => Ok(Some(output.stdout)),
            Some(1..=127) => Ok(None),
            // Binary/non-text cases use an ordinary merge-file failure.
            _ if output
                .stderr
                .windows(b"Cannot merge binary".len())
                .any(|b| b == b"Cannot merge binary") =>
            {
                Ok(None)
            }
            _ => Err(command_error(
                tr(
                    "无法组合选中的同文件变更",
                    "Could not combine the selected changes to the same file",
                ),
                &output,
            )),
        }
    }

    fn describe_commit(
        &self,
        head: &ChangesHead,
        tree: &str,
    ) -> Result<(Vec<FileChange>, String), String> {
        let empty;
        let base = if let Some(oid) = &head.oid {
            oid
        } else {
            let output = checked_input(
                self.command(None)
                    .args(["hash-object", "-w", "-t", "tree", "--stdin"]),
                b"",
                tr(
                    "无法读取初始提交的基准树",
                    "Could not read the base tree of the initial commit",
                ),
            )?;
            empty = object_id(line(&output)?)?;
            &empty
        };
        let output = checked(
            self.command(None).args([
                "diff",
                "--no-ext-diff",
                "--find-renames",
                "--ignore-submodules=none",
                "--name-status",
                "-z",
                base,
                tree,
                "--",
            ]),
            tr(
                "无法读取提交预览的文件列表",
                "Could not read the file list of the commit preview",
            ),
        )?;
        let files = commit_files(&output)?;
        if files.is_empty() {
            return Err(tr("没有可提交的变更", "There are no changes to commit").into());
        }
        let mut command = self.command(None);
        patch::diff_args(&mut command);
        let text =
            patch::read_preview(command.args(["--find-renames", base, tree, "--"]), false)?.text();
        Ok((files, text))
    }

    fn guard_commit(
        &self,
        command: &mut Command,
        scratch: &Path,
        head: &ChangesHead,
        plan: &CommitPlan,
    ) -> Result<CommitGuard, String> {
        // Respect repository/global `core.hooksPath` (e.g. Husky `.husky`, Lefthook, `.githooks`)
        // before falling back to the default `<git-dir>/hooks` directory.
        let original_hooks =
            match run(self
                .command(None)
                .args(["config", "--path", "--get", "core.hooksPath"]))
            {
                Ok(out) if out.status.success() && !out.stdout.is_empty() => {
                    let raw = crate::platform::resolve_git_output_path(
                        &self.worktree.root,
                        &os_bytes(line(&out.stdout)?)?,
                    );
                    if raw.is_absolute() {
                        raw
                    } else {
                        self.worktree.root.join(raw)
                    }
                }
                _ => {
                    let default_hooks = checked(
                        self.command(None)
                            .args(["rev-parse", "--git-path", "hooks"]),
                        tr(
                            "无法读取 Git hooks 路径",
                            "Could not read the Git hooks path",
                        ),
                    )?;
                    let resolved = crate::platform::resolve_git_output_path(
                        &self.worktree.root,
                        &os_bytes(line(&default_hooks)?)?,
                    );
                    if resolved.is_absolute() {
                        resolved
                    } else {
                        self.worktree.root.join(resolved)
                    }
                }
            };
        let hooks = scratch.join("hooks");
        fs::create_dir(&hooks).map_err(io_error)?;
        let guard = CommitGuard {
            prepared: scratch.join("prepared-oid"),
            committed: scratch.join("committed-oid"),
        };
        let transaction = scratch.join("ref-transaction");
        let primary_ref = head.branch_ref.clone().unwrap_or_else(|| "HEAD".into());
        let expected_old = head
            .oid
            .clone()
            .unwrap_or_else(|| "0".repeat(plan.tree.len()));
        let mut written_hooks = Vec::new();
        match fs::read_dir(&original_hooks) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(io_error)?;
                    let name = entry.file_name();
                    if name != "reference-transaction" && executable_hook(&entry.path())? {
                        let hook_path = hooks.join(name);
                        write_hook(&hook_path, FORWARD_HOOK)?;
                        written_hooks.push(hook_path);
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => {
                let path = original_hooks.display();
                return Err(if is_zh() {
                    format!("无法读取 Git hooks 路径 {path}（{error}）")
                } else {
                    format!("Could not read the Git hooks path {path} ({error})")
                });
            }
        }
        let ref_hook_path = hooks.join("reference-transaction");
        write_hook(&ref_hook_path, &reference_hook())?;
        written_hooks.push(ref_hook_path);
        // 在 Windows 上向 WSL2 写入的脚本默认不含 POSIX +x 位，需一次性赋权以便 Linux Git 执行。
        crate::wsl::chmod_executable_if_wsl(&written_hooks)?;
        let root = &self.worktree.root;
        let mut config = std::ffi::OsString::from("core.hooksPath=");
        config.push(crate::platform::git_path_for(root, &hooks));
        command
            .args(["-c"])
            .arg(config)
            .env(
                "GITHALO_ORIGINAL_HOOKS",
                crate::platform::git_path_for(root, &original_hooks),
            )
            .env("GITHALO_COMMIT_REF", &primary_ref)
            .env(
                "GITHALO_COMMIT_BRANCH",
                head.branch_ref.as_deref().unwrap_or_default(),
            )
            .env("GITHALO_COMMIT_OLD", expected_old)
            .env(
                "GITHALO_COMMIT_PARENT",
                head.oid.as_deref().unwrap_or_default(),
            )
            .env("GITHALO_COMMIT_TREE", &plan.tree)
            .env(
                "GITHALO_POST_INDEX",
                crate::platform::git_path_for(root, &plan.remaining),
            )
            .env(
                "GITHALO_COMMIT_PREPARED",
                crate::platform::git_path_for(root, &guard.prepared),
            )
            .env(
                "GITHALO_COMMIT_RECEIPT",
                crate::platform::git_path_for(root, &guard.committed),
            )
            .env(
                "GITHALO_REF_TRANSACTION",
                crate::platform::git_path_for(root, &transaction),
            );
        Ok(guard)
    }

    fn committed_oid(
        &self,
        guard: &CommitGuard,
        previous: &ChangesHead,
    ) -> Result<Option<String>, String> {
        match fs::read(&guard.committed) {
            Ok(receipt) => return object_id(line(&receipt)?).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error(error)),
        }
        match fs::read(&guard.prepared) {
            Ok(prepared) => {
                let oid = object_id(line(&prepared)?)?;
                let current = self.head()?;
                if current.branch_ref == previous.branch_ref
                    && current.oid.as_deref() == Some(oid.as_str())
                {
                    Ok(Some(oid))
                } else if current == *previous {
                    Ok(None)
                } else {
                    Err(if is_zh() {
                        format!("Git 准备提交 {oid} 后检测到外部引用变更")
                    } else {
                        format!(
                            "An external ref change was detected after Git prepared commit {oid}"
                        )
                    })
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error(error)),
        }
    }
}

fn commit_files(bytes: &[u8]) -> Result<Vec<FileChange>, String> {
    let mut records = nul_records(bytes)?;
    let mut files = Vec::new();
    while let Some(code) = records.next() {
        let first = path_bytes(records.next().ok_or(tr(
            "提交预览缺少文件路径",
            "The commit preview has no file path",
        ))?)?;
        let mut previous_path = None;
        let mut path = first;
        let kind = match code.first() {
            Some(b'A') => ChangeKind::Added,
            Some(b'D') => ChangeKind::Deleted,
            Some(b'M') => ChangeKind::Modified,
            Some(b'T') => ChangeKind::TypeChanged,
            Some(b'R' | b'C') => {
                previous_path = Some(path);
                path = path_bytes(records.next().ok_or(tr(
                    "提交预览缺少重命名目标",
                    "The commit preview has no rename target",
                ))?)?;
                if code.starts_with(b"R") {
                    ChangeKind::Renamed
                } else {
                    ChangeKind::Copied
                }
            }
            _ => {
                return Err(tr(
                    "提交预览含未知文件状态",
                    "The commit preview has an unknown file status",
                )
                .into());
            }
        };
        files.push(FileChange {
            path,
            previous_path,
            kind,
        });
    }
    Ok(files)
}

#[cfg(unix)]
fn executable_hook(path: &Path) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file() && metadata.permissions().mode() & 0o111 != 0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error(error)),
    }
}

#[cfg(not(unix))]
fn executable_hook(path: &Path) -> Result<bool, String> {
    Ok(path.is_file())
}

fn write_hook(path: &Path, script: &str) -> Result<(), String> {
    fs::write(path, script).map_err(io_error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io_error)?;
    }
    Ok(())
}

// Git runs all configured commit hooks. Nested Git invocations from those hooks
// should inherit repository configuration instead of the temporary hook router.
const FORWARD_HOOK: &str = r#"#!/bin/sh
name=${0##*/}
original="$GITHALO_ORIGINAL_HOOKS/$name"
[ -x "$original" ] || exit 0
if [ "$name" = post-commit ]; then
    export GIT_INDEX_FILE="$GITHALO_POST_INDEX"
fi
unset GIT_CONFIG_PARAMETERS
exec "$original" "$@"
"#;

// The prepared transaction is the last point at which Git can reject a commit
// before changing any ref. Verify the exact tree, parent and checkout there.
fn reference_hook() -> String {
    REFERENCE_HOOK.replace(
        "__REJECT_MESSAGE__",
        tr(
            "提交的工作树、父提交或索引内容已变化，请刷新并重新确认",
            "The worktree, parent commit or index content of the commit changed. Refresh and confirm again",
        ),
    )
}

const REFERENCE_HOOK: &str = r#"#!/bin/sh
set -e
phase=$1
original="$GITHALO_ORIGINAL_HOOKS/reference-transaction"
if [ -f "$GITHALO_COMMIT_RECEIPT" ]; then
    if [ -x "$original" ]; then
        unset GIT_CONFIG_PARAMETERS
        exec "$original" "$@"
    fi
    exit 0
fi
cat > "$GITHALO_REF_TRANSACTION"
reject() {
    echo '__REJECT_MESSAGE__' >&2
    exit 1
}
matched=
while IFS=' ' read -r old new ref; do
    case "$ref" in
        HEAD|refs/heads/*)
            if [ "$phase" = prepared ]; then
                [ "$ref" = "$GITHALO_COMMIT_REF" ] || [ "$ref" = HEAD ] || reject
                [ "$old" = "$GITHALO_COMMIT_OLD" ] || reject
                branch=$(git symbolic-ref --quiet HEAD) || {
                    status=$?
                    [ "$status" = 1 ] || reject
                    branch=
                }
                [ "$branch" = "$GITHALO_COMMIT_BRANCH" ] || reject
                [ "$(git rev-parse --verify "$new^{tree}")" = "$GITHALO_COMMIT_TREE" ] || reject
                [ "$(git --no-pager show -s --no-show-signature --format=%P "$new")" = "$GITHALO_COMMIT_PARENT" ] || reject
            fi
            if [ "$ref" = "$GITHALO_COMMIT_REF" ]; then
                matched=$new
            fi
            ;;
    esac
done < "$GITHALO_REF_TRANSACTION"
if [ "$phase" = committed ] && [ -n "$matched" ]; then
    printf '%s\n' "$matched" > "$GITHALO_COMMIT_RECEIPT"
fi
if [ -x "$original" ]; then
    (unset GIT_CONFIG_PARAMETERS; exec "$original" "$@") < "$GITHALO_REF_TRANSACTION"
fi
if [ "$phase" = prepared ] && [ -n "$matched" ]; then
    printf '%s\n' "$matched" > "$GITHALO_COMMIT_PREPARED"
fi
"#;
