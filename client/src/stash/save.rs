//! Save the selected checkout, preserving local files while Git cleans up.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::{self, Seek, Write},
    path::Path,
    process::Stdio,
};

use crate::{
    git::{self, checked, os_string, run},
    i18n::{is_zh, tr},
};

use super::{
    CheckoutIdentity, StashEntry, StashSaveOptions, StashSaveOutcome, StashSnapshot,
    ensure_direct_stash, obstructions, operation_failure, read_entries, with_conflicts,
};

pub fn save_stash(
    snapshot: &StashSnapshot,
    options: &StashSaveOptions,
) -> Result<StashSaveOutcome, String> {
    let identity = &snapshot.identity;
    let head = snapshot.head_oid().ok_or(tr(
        "工作树尚无提交，无法创建 Stash",
        "The worktree has no commits yet, so a stash cannot be created",
    ))?;
    if options.message.contains('\0') {
        return Err(tr(
            "Stash 说明含无效的空字符",
            "The stash message contains an invalid null character",
        )
        .into());
    }
    identity.verify_head(&snapshot.head)?;
    ensure_direct_stash(identity)?;
    let empty_index =
        (!options.include_untracked || options.keep_index) && index_is_empty(identity)?;
    if options.keep_index && !empty_index {
        verify_keep_index(identity)?;
    }
    let before = read_entries(identity)?;
    let mut command = identity.command();
    command.args(["stash", "push"]);
    if !options.message.trim().is_empty() {
        command.arg("--message").arg(&options.message);
    }
    if options.include_untracked {
        command.arg("--include-untracked");
    }
    if options.keep_index {
        command.arg("--keep-index");
    }
    if !options.include_untracked && empty_index {
        // Git rejects a pathspec when there are no index entries to match.
        // Verify every path the native whole-tree form could write first.
        verify_empty_index_paths(identity, head)?;
        if !index_is_empty(identity)? {
            return Err(tr(
                "暂存区在保存前已变化，请刷新后重试",
                "The index changed before saving. Refresh and try again",
            )
            .into());
        }
        command.env_remove("GIT_LITERAL_PATHSPECS");
    } else {
        // The pathspec form removes saved changes with a reverse patch,
        // which refuses to overwrite files obstructing restoration of HEAD.
        command.args(["--", "."]);
    }
    identity.verify_head(&snapshot.head)?;
    let output = run(&mut command)?;
    if output.status.success() && output.stdout.trim_ascii_end() == b"No local changes to save" {
        return Ok(StashSaveOutcome::NoChanges);
    }
    let saved_description = saved_description(&output.stdout);
    let saved = saved_description.as_ref().and_then(|description| {
        identify_saved_entry(&before, read_entries(identity).ok()?, head, description)
    });
    if output.status.success()
        && options.keep_index
        && empty_index
        && let Some(entry) = &saved
    {
        // Git skips its keep-index checkout when the saved index tree is empty.
        restore_saved_index(snapshot, entry).map_err(|error| {
            if is_zh() {
                format!("已保存 Stash {}。无法保留原暂存区。{error}", entry.oid)
            } else {
                format!(
                    "Saved stash {}. Could not keep the original index. {error}",
                    entry.oid
                )
            }
        })?;
    }
    let recovered = if !output.status.success()
        && output.stderr.trim_ascii()
            == b"error: No valid patches in input (allow with \"--allow-empty\")"
        && let Some(entry) = &saved
    {
        finish_empty_reverse_patch(snapshot, entry, options.keep_index).map_err(|error| {
            if is_zh() {
                format!(
                    "已保存 Stash {}。Git 无法完成原暂存区处理。{error}",
                    entry.oid
                )
            } else {
                format!(
                    "Saved stash {}. Git could not finish handling the original index. {error}",
                    entry.oid
                )
            }
        })?
    } else {
        false
    };
    if !output.status.success() && !recovered {
        let context = match (&saved, saved_description) {
            (Some(entry), _) => {
                if is_zh() {
                    format!(
                        "已保存 Stash {}。Git 清理工作树或恢复暂存区时失败，当前状态可能已有变化",
                        entry.oid
                    )
                } else {
                    format!(
                        "Saved stash {}. Git failed while cleaning the worktree or restoring the index, so the current state may have changed",
                        entry.oid
                    )
                }
            }
            (None, Some(_)) => tr(
                "Git 已报告保存，未能定位新条目。当前工作树或暂存区可能已有变化",
                "Git reported the save, but the new entry could not be found. The worktree or index may have changed",
            )
            .into(),
            (None, None) => tr("无法保存 Stash", "Could not save the stash").into(),
        };
        return Err(with_conflicts(
            identity,
            operation_failure(&context, &output),
        ));
    }
    if let Err(error) = identity.verify_head(&snapshot.head) {
        return Err(if is_zh() {
            format!("Git 已执行保存。{error}，请检查实际 Stash 列表和工作树")
        } else {
            format!("Git saved the stash. {error}. Check the actual stash list and worktree")
        });
    }
    saved
        .map(|entry| StashSaveOutcome::Saved { oid: entry.oid })
        .ok_or_else(|| {
            tr(
                "Git 已执行保存，但无法唯一确认对应条目。请刷新列表和工作树后核对",
                "Git saved the stash, but the matching entry could not be uniquely confirmed. Refresh the list and worktree and check them",
            )
            .into()
        })
}

fn saved_description(output: &[u8]) -> Option<Vec<u8>> {
    let description = output.strip_prefix(b"Saved working directory and index state ")?;
    // Git collapses whitespace before storing the reflog message.
    let fields = description
        .split(|byte| byte.is_ascii_whitespace() || *byte == b'\x0b')
        .filter(|field| !field.is_empty());
    let mut message = Vec::new();
    for field in fields {
        if !message.is_empty() {
            message.push(b' ');
        }
        message.extend_from_slice(field);
    }
    Some(message)
}

fn identify_saved_entry(
    before: &[StashEntry],
    after: Vec<StashEntry>,
    head: &str,
    description: &[u8],
) -> Option<StashEntry> {
    let matches = |entry: &StashEntry| entry.base_oid == head && entry.log.message == description;
    // Git may omit a reflog update when saving an identical object as the tip.
    if before == after && after.first().is_some_and(matches) {
        return after.into_iter().next();
    }
    let mut old_counts = HashMap::new();
    for entry in before.iter().filter(|e| matches(e)) {
        *old_counts.entry((&entry.oid, &entry.log)).or_insert(0usize) += 1;
    }
    let mut candidate: Option<&StashEntry> = None;
    for entry in after.iter().rev().filter(|e| matches(e)) {
        if let Some(count) = old_counts.get_mut(&(&entry.oid, &entry.log))
            && *count > 0
        {
            *count -= 1;
            continue;
        }
        if candidate.is_some_and(|other| other.oid != entry.oid) {
            return None;
        }
        candidate = Some(entry);
    }
    candidate.cloned()
}

fn finish_empty_reverse_patch(
    snapshot: &StashSnapshot,
    entry: &StashEntry,
    keep_index: bool,
) -> Result<bool, String> {
    let identity = &snapshot.identity;
    identity.verify_head(&snapshot.head)?;
    if !diff_matches(identity, "diff-tree", &[&entry.base_oid, &entry.oid])?
        || !diff_matches(identity, "diff", &["--cached", &entry.base_oid])?
        || !diff_matches(identity, "diff", &[&entry.base_oid])?
    {
        return Ok(false);
    }
    if entry.parent_count == 3 {
        let untracked = checked(
            identity
                .command()
                .args(["ls-tree", "-z", &format!("{}^3", entry.oid), "--"]),
            tr(
                "无法核对已保存的未跟踪文件",
                "Could not check the saved untracked files",
            ),
        )?;
        if !untracked.is_empty() {
            return Ok(false);
        }
    }
    if keep_index {
        // Git's reverse patch was empty, so its subsequent keep-index
        // checkout did not run. Restore only the saved staged changes.
        restore_saved_index(snapshot, entry)?;
    }
    Ok(true)
}

fn restore_saved_index(snapshot: &StashSnapshot, entry: &StashEntry) -> Result<(), String> {
    let identity = &snapshot.identity;
    identity.verify_head(&snapshot.head)?;
    if !diff_matches(identity, "diff", &["--cached", &entry.base_oid])?
        || !diff_matches(identity, "diff", &[&entry.base_oid])?
    {
        return Err(tr(
            "暂存区或工作树已变化，请检查当前改动与保存的 Stash",
            "The index or worktree changed. Check the current changes against the saved stash",
        )
        .into());
    }
    let index = format!("{}^2", entry.oid);
    let patch = checked(
        identity.command().args([
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--binary",
            "--full-index",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--output-indicator-new=+",
            "--output-indicator-old=-",
            "--output-indicator-context= ",
            &entry.base_oid,
            &index,
            "--",
        ]),
        tr(
            "无法读取原暂存区的变更",
            "Could not read the original index changes",
        ),
    )?;
    if !patch.is_empty() {
        let mut input = tempfile::tempfile().map_err(staged_patch_error)?;
        input
            .write_all(&patch)
            .and_then(|_| input.rewind())
            .map_err(staged_patch_error)?;
        identity.verify_head(&snapshot.head)?;
        checked(
            identity
                .command()
                .args(["apply", "--index", "--whitespace=nowarn", "-"])
                .stdin(Stdio::from(input)),
            tr(
                "无法恢复原暂存区的变更",
                "Could not restore the original index changes",
            ),
        )?;
    }
    Ok(())
}

fn diff_matches(identity: &CheckoutIdentity, command: &str, args: &[&str]) -> Result<bool, String> {
    let output = run(identity
        .command()
        .args([
            command,
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
        ])
        .args(args)
        .arg("--"))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(operation_failure(
            tr(
                "无法核对 Stash 清理后的变更",
                "Could not verify the changes after stash cleanup",
            ),
            &output,
        )),
    }
}

fn staged_patch_error(error: io::Error) -> String {
    if is_zh() {
        format!("无法准备原暂存区的变更（{error}）")
    } else {
        format!("Could not prepare the original index changes ({error})")
    }
}

fn verify_keep_index(identity: &CheckoutIdentity) -> Result<(), String> {
    // The keep-index checkout restores missing index paths after the reverse
    // patch. Unlike that patch, checkout may overwrite files in their way.
    verify_assumed_paths(identity)?;
    let deleted = checked(
        identity.command().args([
            "diff-files",
            "--name-only",
            "--diff-filter=D",
            "--ignore-submodules=none",
            "-z",
            "--",
        ]),
        tr(
            "无法检查保留暂存区涉及的路径",
            "Could not check the paths affected by keeping the index",
        ),
    )?;
    let root = &identity.worktree.root;
    for path in deleted.split(|&byte| byte == 0).filter(|p| !p.is_empty()) {
        if let Some(obstruction) = obstructions::occupied_path(root, Path::new(&os_string(path)?))?
        {
            return Err(if is_zh() {
                format!(
                    "保留暂存区会覆盖工作树中的路径 {obstruction:?}，请移开此路径或取消「保留暂存区」后重试"
                )
            } else {
                format!(
                    "Keeping the index would overwrite the path {obstruction:?} in the worktree. Move it away or turn off Keep index and try again"
                )
            });
        }
    }
    Ok(())
}

fn verify_assumed_paths(identity: &CheckoutIdentity) -> Result<(), String> {
    let flagged = checked(
        identity
            .command()
            .args(["ls-files", "--stage", "-v", "-z", "--"]),
        tr(
            "无法读取暂存区路径状态",
            "Could not read the index path states",
        ),
    )?;
    let mut assumed = flagged
        .split(|&b| b == 0)
        .filter_map(|record| record.strip_prefix(b"h "))
        .peekable();
    if assumed.peek().is_none() {
        return Ok(());
    }
    let unavailable = |error| {
        if is_zh() {
            format!("无法核对 assume-unchanged 路径（{error}）")
        } else {
            format!("Could not check the assume-unchanged paths ({error})")
        }
    };

    // Keep attribute and index context inside `git_dir` (same filesystem & compatible with `core.splitIndex`).
    let scratch = tempfile::tempdir_in(&identity.git.git_dir).map_err(unavailable)?;
    let index = scratch.path().join("index");
    fs::copy(identity.git.git_dir.join("index"), &index).map_err(unavailable)?;
    let mut input = tempfile::tempfile().map_err(unavailable)?;
    let mut paths = BTreeSet::new();
    for row in assumed {
        let (_, path) = git::split_at_byte(row, b'\t').ok_or(tr(
            "Git 返回了无效的暂存区路径",
            "Git returned an invalid index path",
        ))?;
        paths.insert(path);
        input
            .write_all(row)
            .and_then(|_| input.write_all(&[0]))
            .map_err(unavailable)?;
    }
    input.rewind().map_err(unavailable)?;
    let command = || {
        let mut command = identity.command();
        command
            .env(
                "GIT_INDEX_FILE",
                crate::platform::git_path_for(&identity.worktree.root, &index),
            )
            .args([
                "-c",
                "core.splitIndex=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.ignoreStat=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]);
        command
    };
    checked(
        command()
            .args(["update-index", "-z", "--index-info"])
            .stdin(Stdio::from(input)),
        tr(
            "无法准备核对 assume-unchanged 路径的临时索引",
            "Could not prepare a temporary index to check assume-unchanged paths",
        ),
    )?;
    let changed = checked(
        command().args([
            "diff",
            "--name-only",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "-z",
            "--",
        ]),
        tr(
            "无法核对 assume-unchanged 路径的磁盘内容",
            "Could not check the on-disk content of assume-unchanged paths",
        ),
    )?;
    if let Some(path) = changed.split(|&b| b == 0).find(|path| paths.contains(path)) {
        let path = os_string(path)?;
        return Err(if is_zh() {
            format!(
                "路径 {path:?} 设置了 assume-unchanged，且磁盘内容与暂存区不一致。请先检查该路径或取消「保留暂存区」"
            )
        } else {
            format!(
                "The path {path:?} is marked assume-unchanged and its on-disk content differs from the index. Check the path first or turn off Keep index"
            )
        });
    }
    Ok(())
}

fn index_is_empty(identity: &CheckoutIdentity) -> Result<bool, String> {
    checked(
        identity
            .command()
            .args(["ls-files", "--cached", "-z", "--"]),
        tr("无法读取暂存区路径", "Could not read the index paths"),
    )
    .map(|paths| paths.is_empty())
}

fn verify_empty_index_paths(identity: &CheckoutIdentity, head: &str) -> Result<(), String> {
    let tracked = checked(
        identity.command().args([
            "ls-tree",
            "--full-tree",
            "--name-only",
            "-r",
            "-z",
            head,
            "--",
        ]),
        tr(
            "无法读取当前提交的文件路径",
            "Could not read the file paths of the current commit",
        ),
    )?;
    let root = &identity.worktree.root;
    for path in tracked.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        if let Some(obstruction) = obstructions::occupied_path(root, Path::new(&os_string(path)?))?
        {
            return Err(if is_zh() {
                format!("暂存区为空，Git 恢复基线会覆盖路径 {obstruction:?}。请移开此路径后重试")
            } else {
                format!(
                    "The index is empty, and restoring the baseline would overwrite the path {obstruction:?}. Move it away and try again"
                )
            });
        }
    }
    Ok(())
}
