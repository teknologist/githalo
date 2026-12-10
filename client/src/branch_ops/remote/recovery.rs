use crate::wsl::GitCommandExt as _;
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hasher};
use std::io::Read;
use std::process::{Command, Stdio};

use super::super::operation_failure;
use super::{
    RemotePreview, WorktreeState, branch_key, branch_name, command_config, use_stored_history,
};
use crate::git::{checked, commit_oid, failure, run};
use crate::i18n::{is_zh, tr};

pub(super) fn fast_forward(preview: &RemotePreview, oid: &str) -> Result<String, String> {
    let state = &preview.state;
    let old = preview.head_oid();
    state.verify()?;
    let before = LocalChanges::read(state, old)?;
    let mut command = state.command();
    let name = branch_name(preview.branch_ref())?;
    let merge_options = branch_key(&name, ".mergeoptions");
    command_config(
        &mut command,
        &[
            (&merge_options, OsStr::new("")),
            (OsStr::new("submodule.recurse"), OsStr::new("false")),
        ],
    );
    use_stored_history(&mut command);
    state.verify()?;
    let output = run(command.args([
        "merge",
        "--ff-only",
        "--no-autostash",
        "--no-overwrite-ignore",
        "--",
        oid,
    ]))?;
    if output.status.success() {
        return commit_oid(&state.target.root, preview.branch_ref());
    }
    let reason = operation_failure(tr("无法仅快进拉取", "Could not fast-forward pull"), &output);
    let report = match recover(state, old, oid, &before) {
        Ok(false) => reason,
        Ok(true) => {
            if is_zh() {
                format!("{reason}。已恢复快进前的暂存区和工作区，HEAD 仍是 {old}")
            } else {
                format!(
                    "{reason}. Restored the index and working tree from before the fast-forward. HEAD is still {old}."
                )
            }
        }
        Err(error) => {
            let status = describe_unrestored(state, old, &before);
            if is_zh() {
                format!(
                    "{reason}。{status}。{error}。已保留现状，恢复参考为原 HEAD {old} 和拉取目标 {oid}"
                )
            } else {
                format!(
                    "{reason}. {status}. {error}. Left the state as is. For recovery, use the old HEAD {old} and the pull target {oid}."
                )
            }
        }
    };
    Err(report)
}

fn recover(
    state: &WorktreeState,
    old: &str,
    incoming: &str,
    before: &LocalChanges,
) -> Result<bool, String> {
    state.verify()?;
    if LocalChanges::read(state, old)? == *before {
        return Ok(false);
    }
    let mut ancestry = state.command();
    use_stored_history(&mut ancestry);
    checked(
        ancestry.args(["merge-base", "--is-ancestor", old, incoming]),
        tr(
            "无法确认变更来自本次快进",
            "Could not confirm that the changes came from this fast-forward",
        ),
    )?;
    // A rejected ref transaction can leave the checkout at the incoming tree.
    // Only invert this transition if both comparisons show the original edits.
    if LocalChanges::read(state, incoming)? != *before {
        return Err(tr(
            "暂存区或工作区含无法归于本次快进的变化",
            "The index or working tree has changes that cannot be attributed to this fast-forward",
        )
        .into());
    }
    state.verify()?;
    let mut rollback = state.command();
    use_stored_history(&mut rollback);
    // Git takes the real index lock and refuses to overwrite conflicting
    // worktree edits or untracked files. Only the checkout is rolled back.
    checked(
        rollback.args([
            "-c",
            "submodule.recurse=false",
            "read-tree",
            "-m",
            "-u",
            incoming,
            old,
        ]),
        tr(
            "无法安全恢复快进前的暂存区和工作区",
            "Could not safely restore the index and working tree from before the fast-forward",
        ),
    )?;
    state.verify()?;
    if LocalChanges::read(state, old)? != *before {
        return Err(tr(
            "回退后的本地状态仍有变化",
            "The local state still differs after rolling back",
        )
        .into());
    }
    Ok(true)
}

fn describe_unrestored(state: &WorktreeState, old: &str, before: &LocalChanges) -> String {
    let current = match state.reread() {
        Ok(current) => current,
        Err(reason) => {
            return if is_zh() {
                format!("无法核对实际 HEAD、暂存区和工作区（{reason}）")
            } else {
                format!("Could not verify the actual HEAD, index and working tree ({reason})")
            };
        }
    };
    let branch = current
        .branch_ref
        .as_deref()
        .unwrap_or_else(|| OsStr::new(tr("分离 HEAD", "detached HEAD")));
    let oid = current
        .head_oid
        .as_deref()
        .unwrap_or(tr("无提交", "no commit"));
    let head = if is_zh() {
        format!("实际 HEAD {oid}（{}）", branch.to_string_lossy())
    } else {
        format!("Actual HEAD {oid} ({})", branch.to_string_lossy())
    };
    match LocalChanges::read(&current, old) {
        Ok(after) => {
            let index = if after.index == before.index {
                tr("暂存区未变化", "Index unchanged")
            } else {
                tr("暂存区已变化", "Index changed")
            };
            let worktree = if after.worktree == before.worktree {
                tr("已跟踪文件未变化", "Tracked files unchanged")
            } else {
                tr("已跟踪文件已变化", "Tracked files changed")
            };
            format!("{head}，{index}，{worktree}")
        }
        Err(reason) => {
            if is_zh() {
                format!("{head}，无法核对暂存区和工作区（{reason}）")
            } else {
                format!("{head}. Could not verify the index and working tree ({reason})")
            }
        }
    }
}

#[derive(Eq, PartialEq)]
struct LocalChanges {
    index: (u64, u64),
    worktree: (u64, u64),
}

impl LocalChanges {
    fn read(state: &WorktreeState, tree: &str) -> Result<Self, String> {
        let mut index = diff_command(state);
        let mut worktree = diff_command(state);
        Ok(Self {
            index: fingerprint(index.args(["--cached", "--raw", "--no-abbrev", "-z", tree, "--"]))?,
            worktree: fingerprint(worktree.args(["--full-index", "--patch", tree, "--"]))?,
        })
    }
}

fn diff_command(state: &WorktreeState) -> Command {
    let mut command = state.command();
    use_stored_history(&mut command);
    command.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--ignore-submodules=none",
        "--submodule=short",
    ]);
    command
}

fn fingerprint(command: &mut Command) -> Result<(u64, u64), String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .git_spawn()
        .map_err(|error| {
            if is_zh() {
                format!("无法核对本地变更（{error}）")
            } else {
                format!("Could not verify local changes ({error})")
            }
        })?;
    let mut stdout = child.stdout.take().expect("piped Git output");
    let (signature, output) = std::thread::scope(|scope| {
        let reader = scope.spawn(move || -> std::io::Result<_> {
            let mut hasher = DefaultHasher::new();
            let mut length = 0;
            let mut bytes = Vec::with_capacity(8192);
            loop {
                bytes.clear();
                let count = stdout.by_ref().take(8192).read_to_end(&mut bytes)?;
                if count == 0 {
                    return Ok((hasher.finish(), length));
                }
                length += count as u64;
                hasher.write(&bytes);
            }
        });
        let output = child.wait_with_output();
        (reader.join().expect("Git diff reader"), output)
    });
    let output = output.map_err(|error| {
        if is_zh() {
            format!("无法核对本地变更（{error}）")
        } else {
            format!("Could not verify local changes ({error})")
        }
    })?;
    if !output.status.success() {
        return Err(failure(
            tr("无法核对本地变更", "Could not verify local changes"),
            &output,
        ));
    }
    signature.map_err(|error| {
        if is_zh() {
            format!("无法核对本地变更（{error}）")
        } else {
            format!("Could not verify local changes ({error})")
        }
    })
}
