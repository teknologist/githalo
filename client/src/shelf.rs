//! Patch-based Shelf storage under `<git-common-dir>/githalo-shelf`: shelve selected files
//! without touching `refs/stash`, preview per-file diffs, unshelve, and delete entries.

use crate::wsl::GitCommandExt as _;
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    git::{self, WorktreeIdentity, checked, failure, os_string, run, worktree_identity},
    i18n::{is_zh, tr},
    staging::{self, ChangeKind, ChangesHead},
    worktree::WorktreeTarget,
};

const SHELF_DIR: &str = "githalo-shelf";
const META_FILE: &str = "meta.txt";
const PATCH_FILE: &str = "changes.patch";
const FILES_FILE: &str = "files.txt";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShelfFile {
    pub path: PathBuf,
    pub status: String,
    pub patch_file: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShelfEntry {
    pub id: String,
    pub name: String,
    pub created_at_secs: u64,
    pub branch: String,
    pub base_oid: String,
    pub files: Vec<ShelfFile>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShelfSnapshot {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    common_dir: PathBuf,
    entries: Vec<ShelfEntry>,
}

impl ShelfSnapshot {
    pub fn worktree(&self) -> &WorktreeTarget {
        &self.worktree
    }

    pub fn entries(&self) -> &[ShelfEntry] {
        &self.entries
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnshelveOutcome {
    Restored { kept: bool },
}

/// Read all shelved patch bundles stored for the repository containing `target`.
pub fn list_shelves(target: &WorktreeTarget) -> Result<ShelfSnapshot, String> {
    let checkout = Checkout::read(target)?;
    let root = checkout.shelf_root();
    let mut entries = Vec::new();
    if root.is_dir() {
        let dir_entries = fs::read_dir(&root).map_err(|e| {
            if is_zh() {
                format!("无法读取 Shelf 目录（{e}）")
            } else {
                format!("Could not read the Shelf directory ({e})")
            }
        })?;
        for item in dir_entries {
            let Ok(item) = item else { continue };
            let path = item.path();
            if !path.is_dir() {
                continue;
            }
            if let Ok(entry) = read_entry(&path) {
                entries.push(entry);
            }
        }
    }
    entries.sort_by(|a, b| {
        b.created_at_secs
            .cmp(&a.created_at_secs)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(ShelfSnapshot {
        worktree: target.clone(),
        identity: checkout.identity,
        common_dir: checkout.common_dir,
        entries,
    })
}

/// Shelve the selected `paths` (or all current non-conflicted changed paths if `paths` is empty)
/// into a patch bundle under `<git-common-dir>/githalo-shelf` without modifying `refs/stash`.
pub fn shelve_files(
    target: &WorktreeTarget,
    name: &str,
    paths: &[PathBuf],
    keep_local: bool,
) -> Result<ShelfEntry, String> {
    let checkout = Checkout::read(target)?;
    let snapshot = staging::changes(target)?;
    let mut candidates: Vec<(PathBuf, Option<PathBuf>, String, bool)> = Vec::new();

    let requested: Vec<PathBuf> = if paths.is_empty() {
        let mut all = Vec::new();
        for f in snapshot.staged.iter().chain(snapshot.unstaged.iter()) {
            if matches!(f.kind, ChangeKind::Conflicted(_)) {
                return Err(tr(
                    "存在未解决的冲突文件，无法执行 Shelf 搁置",
                    "There are unresolved conflict files, so Shelf cannot be used",
                )
                .into());
            }
            if !all.contains(&f.path) {
                all.push(f.path.clone());
            }
        }
        all
    } else {
        for p in paths {
            verify_relative_path(p)?;
        }
        paths.to_vec()
    };

    if requested.is_empty() {
        return Err(tr(
            "没有可搁置的本地改动",
            "There are no local changes to shelve",
        )
        .into());
    }

    for path in &requested {
        let staged = snapshot.staged.iter().find(|f| &f.path == path);
        let unstaged = snapshot.unstaged.iter().find(|f| &f.path == path);
        if staged.is_none() && unstaged.is_none() {
            return Err(if is_zh() {
                format!("文件 {} 当前没有可搁置的改动", path.display())
            } else {
                format!("File {} has no changes to shelve", path.display())
            });
        }
        if staged.is_some_and(|f| matches!(f.kind, ChangeKind::Conflicted(_)))
            || unstaged.is_some_and(|f| matches!(f.kind, ChangeKind::Conflicted(_)))
        {
            return Err(if is_zh() {
                format!("文件 {} 处于冲突状态，无法搁置", path.display())
            } else {
                format!(
                    "File {} is in conflict and cannot be shelved",
                    path.display()
                )
            });
        }
        let unborn_mixed = snapshot.head.oid.is_none() && staged.is_some() && unstaged.is_some();
        if unborn_mixed && !keep_local {
            let path = path.display();
            return Err(if is_zh() {
                format!(
                    "{path} 在首次提交前同时有已暂存和未暂存版本。请使用「仅保存补丁副本」保留两份本地内容，或先统一版本。"
                )
            } else {
                format!(
                    "{path} has both staged and unstaged versions before the first commit. Use \"Save patch copy only\" to keep both local versions, or make them the same first."
                )
            });
        }
        let is_untracked =
            staged.is_none() && unstaged.is_some_and(|f| matches!(f.kind, ChangeKind::Untracked));
        let prev_path = staged
            .and_then(|f| f.previous_path.clone())
            .or_else(|| unstaged.and_then(|f| f.previous_path.clone()));
        let status = if is_untracked {
            "U".to_owned()
        } else {
            let kind = staged.or(unstaged).map(|f| &f.kind);
            match kind {
                Some(ChangeKind::Added) => "A",
                Some(ChangeKind::Deleted) => "D",
                Some(ChangeKind::Renamed) => "R",
                Some(ChangeKind::Copied) => "C",
                _ => "M",
            }
            .to_owned()
        };
        candidates.push((
            path.clone(),
            prev_path,
            status,
            is_untracked || unborn_mixed,
        ));
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let id = format!("shelf-{}-{}", now.as_secs(), now.subsec_nanos());
    let shelf_dir = checkout.shelf_root().join(&id);
    fs::create_dir_all(&shelf_dir).map_err(|e| {
        if is_zh() {
            format!("无法创建 Shelf 目录（{e}）")
        } else {
            format!("Could not create the Shelf directory ({e})")
        }
    })?;

    let mut combined_patch = Vec::new();
    let mut files = Vec::new();

    for (index, (path, prev_path, status, is_untracked)) in candidates.iter().enumerate() {
        let patch = match checkout.build_file_patch(
            &snapshot.head,
            path,
            prev_path.as_deref(),
            *is_untracked,
        ) {
            Ok(patch) => patch,
            Err(error) => {
                let _ = fs::remove_dir_all(&shelf_dir);
                return Err(error);
            }
        };
        if patch.is_empty() {
            let _ = fs::remove_dir_all(&shelf_dir);
            return Err(if is_zh() {
                format!("文件 {} 未产生可保存的补丁差异", path.display())
            } else {
                format!("File {} produced no patch diff to save", path.display())
            });
        }
        let patch_name = format!("file-{index}.patch");
        if let Err(e) = fs::write(shelf_dir.join(&patch_name), &patch) {
            let _ = fs::remove_dir_all(&shelf_dir);
            return Err(if is_zh() {
                format!("无法写入补丁文件（{e}）")
            } else {
                format!("Could not write the patch file ({e})")
            });
        }
        combined_patch.extend_from_slice(&patch);
        if !combined_patch.ends_with(b"\n") {
            combined_patch.push(b'\n');
        }
        files.push(ShelfFile {
            path: path.clone(),
            status: status.clone(),
            patch_file: patch_name,
        });
    }

    let branch = snapshot
        .head
        .branch_ref
        .as_deref()
        .map(|r| {
            let s = r.to_string_lossy();
            s.strip_prefix("refs/heads/").unwrap_or(&s).to_owned()
        })
        .unwrap_or_else(|| tr("分离 HEAD", "detached HEAD").to_owned());
    let base_oid = snapshot.head.oid.clone().unwrap_or_default();
    let title = if name.trim().is_empty() {
        if is_zh() {
            format!("搁置 {} 个文件（{branch}）", files.len())
        } else {
            format!("Shelved {} files ({branch})", files.len())
        }
    } else {
        name.trim().lines().next().unwrap_or("Shelf").to_owned()
    };

    let entry = ShelfEntry {
        id: id.clone(),
        name: title,
        created_at_secs: now.as_secs(),
        branch,
        base_oid,
        files,
    };

    if let Err(e) = write_entry_files(&shelf_dir, &entry, &combined_patch) {
        let _ = fs::remove_dir_all(&shelf_dir);
        return Err(e);
    }

    if !keep_local {
        for (path, prev_path, _, is_untracked) in &candidates {
            if let Err(err) = checkout.revert_shelved_path(
                &snapshot.head,
                path,
                prev_path.as_deref(),
                *is_untracked,
            ) {
                let (name, path) = (&entry.name, path.display());
                return Err(if is_zh() {
                    format!("补丁已保存到 Shelf（{name}），但清理本地文件 {path} 失败：{err}")
                } else {
                    format!(
                        "The patch was saved to Shelf ({name}), but cleaning up local file {path} failed: {err}"
                    )
                });
            }
        }
    }

    Ok(entry)
}

/// Read the stored unified diff preview for a single file inside a Shelf entry.
pub fn file_diff(
    target: &WorktreeTarget,
    entry: &ShelfEntry,
    file: &ShelfFile,
) -> Result<String, String> {
    verify_single_component(&entry.id, "Shelf ID")?;
    verify_single_component(&file.patch_file, tr("补丁文件名", "patch file name"))?;
    let checkout = Checkout::read(target)?;
    let patch_path = checkout.shelf_root().join(&entry.id).join(&file.patch_file);
    let data = fs::read(&patch_path).map_err(|e| {
        if is_zh() {
            format!("无法读取 Shelf 补丁（{e}）")
        } else {
            format!("Could not read the Shelf patch ({e})")
        }
    })?;
    let limit = 512 * 1024;
    if data.len() > limit {
        let mut text = String::from_utf8_lossy(&data[..limit]).into_owned();
        text.push_str(tr(
            "\n… 差异较大，仅预览前 512 KiB …",
            "\n… Large diff, previewing only the first 512 KiB …",
        ));
        Ok(text)
    } else {
        Ok(String::from_utf8_lossy(&data).into_owned())
    }
}

/// Apply a shelved patch bundle back into `target`. Removes the entry on success unless `keep_entry` is true.
pub fn unshelve(
    snapshot: &ShelfSnapshot,
    entry: &ShelfEntry,
    keep_entry: bool,
) -> Result<UnshelveOutcome, String> {
    restore_patch_files(snapshot, entry, None, keep_entry)
}

/// Restore checked files in manifest order. A partial restore always keeps the complete shelf.
pub fn unshelve_files(
    snapshot: &ShelfSnapshot,
    entry: &ShelfEntry,
    paths: &[PathBuf],
    keep_entry: bool,
) -> Result<UnshelveOutcome, String> {
    restore_patch_files(snapshot, entry, Some(paths), keep_entry)
}

fn restore_patch_files(
    snapshot: &ShelfSnapshot,
    entry: &ShelfEntry,
    paths: Option<&[PathBuf]>,
    keep_entry: bool,
) -> Result<UnshelveOutcome, String> {
    verify_single_component(&entry.id, "Shelf ID")?;
    let checkout = Checkout::read(&snapshot.worktree)?;
    if checkout.identity != snapshot.identity || checkout.common_dir != snapshot.common_dir {
        return Err(tr(
            "工作树状态已变化，请刷新 Shelf 列表",
            "The worktree state changed. Refresh the Shelf list",
        )
        .into());
    }
    let dir = checkout.shelf_root().join(&entry.id);
    if fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(tr(
            "无效的 Shelf 目录（不允许符号链接）",
            "Invalid Shelf directory (symlinks are not allowed)",
        )
        .into());
    }
    if !snapshot.entries.contains(entry) || read_entry(&dir)? != *entry {
        return Err(tr(
            "Shelf 条目已变化，请刷新后重新选择文件",
            "The Shelf entry changed. Refresh and select the files again",
        )
        .into());
    }
    let selected = paths.map(|paths| paths.iter().collect::<std::collections::BTreeSet<_>>());
    let partial = if let Some(selected) = &selected {
        let matched = entry
            .files
            .iter()
            .filter(|file| selected.contains(&file.path))
            .count();
        if matched == 0 || matched != selected.len() {
            return Err(tr(
                "请选择此 Shelf 中的有效文件",
                "Select valid files from this Shelf",
            )
            .into());
        }
        matched < entry.files.len()
    } else {
        false
    };
    let keep_entry = keep_entry || partial;
    let patch = if partial {
        let mut bytes = Vec::new();
        for file in entry.files.iter().filter(|f| {
            selected
                .as_ref()
                .is_some_and(|paths| paths.contains(&f.path))
        }) {
            verify_single_component(&file.patch_file, tr("补丁文件名", "patch file name"))?;
            bytes.extend(fs::read(dir.join(&file.patch_file)).map_err(|e| {
                if is_zh() {
                    format!("无法读取选中的补丁（{e}）")
                } else {
                    format!("Could not read the selected patch ({e})")
                }
            })?);
            if !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
        }
        bytes
    } else {
        fs::read(dir.join(PATCH_FILE)).map_err(|e| {
            if is_zh() {
                format!("无法读取 Shelf 补丁（{e}）")
            } else {
                format!("Could not read the Shelf patch ({e})")
            }
        })?
    };
    let output = run_input(
        checkout
            .write_command()
            .args(["apply", "--3way", "--whitespace=nowarn", "-"]),
        &patch,
    )?;
    if !output.status.success() {
        let details = operation_details(&output);
        return Err(if is_zh() {
            format!("恢复 Shelf 失败，原条目已保留（{details}）")
        } else {
            format!("Restoring the Shelf failed. The original entry was kept ({details})")
        });
    }
    if !keep_entry {
        fs::remove_dir_all(&dir)
            .map_err(|e| if is_zh() { format!("补丁已恢复到工作区，但移除 Shelf 记录失败（{e}）") } else { format!("The patch was restored to the worktree, but removing the Shelf record failed ({e})") })?;
    }
    Ok(UnshelveOutcome::Restored { kept: keep_entry })
}

/// Delete a stored Shelf entry.
pub fn delete_shelf(snapshot: &ShelfSnapshot, entry: &ShelfEntry) -> Result<(), String> {
    verify_single_component(&entry.id, "Shelf ID")?;
    let checkout = Checkout::read(&snapshot.worktree)?;
    if checkout.identity != snapshot.identity || checkout.common_dir != snapshot.common_dir {
        return Err(tr(
            "工作树状态已变化，请刷新 Shelf 列表",
            "The worktree state changed. Refresh the Shelf list",
        )
        .into());
    }
    let dir = checkout.shelf_root().join(&entry.id);
    let meta = fs::symlink_metadata(&dir).map_err(|_| {
        tr(
            "所选 Shelf 条目已不存在，请刷新列表",
            "The selected Shelf entry no longer exists. Refresh the list",
        )
        .to_owned()
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(tr(
            "所选 Shelf 条目无效或已不存在，请刷新列表",
            "The selected Shelf entry is invalid or no longer exists. Refresh the list",
        )
        .into());
    }
    fs::remove_dir_all(&dir).map_err(|e| {
        if is_zh() {
            format!("无法删除 Shelf 条目（{e}）")
        } else {
            format!("Could not delete the Shelf entry ({e})")
        }
    })
}

struct Checkout {
    worktree: WorktreeTarget,
    identity: WorktreeIdentity,
    common_dir: PathBuf,
}

impl Checkout {
    fn read(target: &WorktreeTarget) -> Result<Self, String> {
        let identity = worktree_identity(&target.root)?;
        let common_dir = git::common_dir(&target.root)?;
        Ok(Self {
            worktree: target.clone(),
            identity,
            common_dir,
        })
    }

    fn shelf_root(&self) -> PathBuf {
        self.common_dir.join(SHELF_DIR)
    }

    fn command(&self) -> Command {
        let mut cmd = git::worktree_command(&self.worktree.root, &self.identity.git_dir);
        cmd.env("GIT_NO_REPLACE_OBJECTS", "1").env("LC_ALL", "C");
        cmd
    }

    fn write_command(&self) -> Command {
        self.command()
    }

    fn build_file_patch(
        &self,
        head: &ChangesHead,
        path: &Path,
        previous_path: Option<&Path>,
        is_untracked: bool,
    ) -> Result<Vec<u8>, String> {
        if is_untracked {
            let output = run(self
                .command()
                .args([
                    "-c",
                    "diff.suppressBlankEmpty=false",
                    "diff",
                    "--no-index",
                    "--binary",
                    "--no-color",
                    "--no-ext-diff",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    "--",
                    "/dev/null",
                ])
                .arg(path))?;
            // `git diff --no-index` returns exit code 1 when files differ.
            if matches!(output.status.code(), Some(0 | 1)) {
                return Ok(output.stdout);
            }
            return Err(failure(
                tr(
                    "无法生成未跟踪文件的 Shelf 补丁",
                    "Could not create the Shelf patch for untracked files",
                ),
                &output,
            ));
        }

        let mut cmd = self.command();
        cmd.args([
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--binary",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ]);
        if let Some(oid) = &head.oid {
            cmd.arg(oid);
        } else {
            cmd.arg("--cached");
        }
        cmd.arg("--").arg(path);
        if let Some(prev) = previous_path {
            cmd.arg(prev);
        }
        let output = checked(
            &mut cmd,
            tr("无法生成 Shelf 补丁", "Could not create the Shelf patch"),
        )?;
        if !output.is_empty() {
            return Ok(output);
        }
        // Fallback for unborn branch unstaged or staged-only edge cases
        let mut fallback = self.command();
        fallback
            .args([
                "-c",
                "diff.suppressBlankEmpty=false",
                "diff",
                "--cached",
                "--binary",
                "--no-color",
                "--no-ext-diff",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--",
            ])
            .arg(path);
        if let Some(prev) = previous_path {
            fallback.arg(prev);
        }
        checked(
            &mut fallback,
            tr("无法生成 Shelf 补丁", "Could not create the Shelf patch"),
        )
    }

    fn path_exists_in_head(&self, head: &ChangesHead, path: &Path) -> Result<bool, String> {
        let Some(oid) = head.oid.as_deref() else {
            return Ok(false);
        };
        let output = checked(
            self.command().args(["ls-tree", "-z", oid, "--"]).arg(path),
            tr(
                "无法检查 HEAD 中的文件",
                "Could not check the files in HEAD",
            ),
        )?;
        Ok(!output.is_empty())
    }

    fn revert_shelved_path(
        &self,
        head: &ChangesHead,
        path: &Path,
        previous_path: Option<&Path>,
        is_untracked: bool,
    ) -> Result<(), String> {
        if is_untracked {
            let full = self.worktree.root.join(path);
            let meta = fs::symlink_metadata(&full).map_err(|e| {
                if is_zh() {
                    format!("无法访问未跟踪文件 {}（{e}）", path.display())
                } else {
                    format!("Could not access untracked file {} ({e})", path.display())
                }
            })?;
            if meta.file_type().is_symlink() {
                fs::remove_file(&full).map_err(|e| {
                    if is_zh() {
                        format!("无法移除未跟踪符号链接 {}（{e}）", path.display())
                    } else {
                        format!(
                            "Could not remove untracked symlink {} ({e})",
                            path.display()
                        )
                    }
                })?;
            } else if meta.is_dir() {
                if contains_nested_git(&full) {
                    return Err(tr("未跟踪目录包含嵌套 Git 仓库，为安全起见拒绝自动清理", "The untracked directory contains a nested Git repository, so automatic cleanup was refused for safety").into());
                }
                fs::remove_dir_all(&full).map_err(|e| {
                    if is_zh() {
                        format!("无法移除未跟踪目录 {}（{e}）", path.display())
                    } else {
                        format!(
                            "Could not remove untracked directory {} ({e})",
                            path.display()
                        )
                    }
                })?;
            } else {
                fs::remove_file(&full).map_err(|e| {
                    if is_zh() {
                        format!("无法移除未跟踪文件 {}（{e}）", path.display())
                    } else {
                        format!("Could not remove untracked file {} ({e})", path.display())
                    }
                })?;
            }
            return Ok(());
        }
        if self.path_exists_in_head(head, path)?
            && let Some(oid) = head.oid.as_deref()
        {
            checked(
                self.write_command()
                    .args(["restore", "--staged", "--worktree"])
                    .arg(format!("--source={oid}"))
                    .arg("--")
                    .arg(path),
                tr(
                    "无法还原已搁置的跟踪文件",
                    "Could not restore the shelved tracked files",
                ),
            )?;
        } else {
            checked(
                self.write_command()
                    .args(["rm", "--force", "--quiet", "--"])
                    .arg(path),
                tr(
                    "无法移除已搁置的新文件",
                    "Could not remove the shelved new files",
                ),
            )?;
        }
        if let Some(prev) = previous_path
            && self.path_exists_in_head(head, prev)?
            && let Some(oid) = head.oid.as_deref()
        {
            checked(
                self.write_command()
                    .args(["restore", "--staged", "--worktree"])
                    .arg(format!("--source={oid}"))
                    .arg("--")
                    .arg(prev),
                tr(
                    "无法还原重命名前的原文件",
                    "Could not restore the original files before the rename",
                ),
            )?;
        }
        Ok(())
    }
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

fn write_entry_files(dir: &Path, entry: &ShelfEntry, combined_patch: &[u8]) -> Result<(), String> {
    fs::write(dir.join(PATCH_FILE), combined_patch).map_err(|e| {
        if is_zh() {
            format!("无法写入汇总补丁（{e}）")
        } else {
            format!("Could not write the combined patch ({e})")
        }
    })?;

    let mut files_buf = Vec::new();
    for f in &entry.files {
        files_buf.extend_from_slice(f.status.as_bytes());
        files_buf.push(0);
        files_buf.extend_from_slice(f.patch_file.as_bytes());
        files_buf.push(0);
        files_buf.extend_from_slice(f.path.as_os_str().as_encoded_bytes());
        files_buf.push(0);
    }
    fs::write(dir.join(FILES_FILE), files_buf).map_err(|e| {
        if is_zh() {
            format!("无法写入文件清单（{e}）")
        } else {
            format!("Could not write the file list ({e})")
        }
    })?;

    let meta = format!(
        "{}\n{}\n{}\n{}\n{}\n",
        entry.id, entry.created_at_secs, entry.branch, entry.base_oid, entry.name
    );
    fs::write(dir.join(META_FILE), meta).map_err(|e| {
        if is_zh() {
            format!("无法写入 Shelf 元数据（{e}）")
        } else {
            format!("Could not write the Shelf metadata ({e})")
        }
    })?;
    Ok(())
}

fn read_entry(dir: &Path) -> Result<ShelfEntry, String> {
    let expected_id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(tr("无效的 Shelf 目录名", "Invalid Shelf directory name"))?;
    verify_single_component(expected_id, "Shelf ID")?;
    let meta = fs::read_to_string(dir.join(META_FILE)).map_err(|e| e.to_string())?;
    let mut lines = meta.lines();
    let id = lines.next().ok_or(tr("缺少 ID", "Missing ID"))?.to_owned();
    verify_single_component(&id, "Shelf ID")?;
    if id != expected_id {
        return Err(tr(
            "Shelf 元数据 ID 与目录名不匹配",
            "The Shelf metadata ID does not match the directory name",
        )
        .into());
    }
    let created_at_secs: u64 = lines
        .next()
        .ok_or(tr("缺少时间戳", "Missing timestamp"))?
        .parse()
        .map_err(|_| tr("无效时间戳", "Invalid timestamp"))?;
    let branch = lines
        .next()
        .ok_or(tr("缺少分支", "Missing branch"))?
        .to_owned();
    let base_oid = lines
        .next()
        .ok_or(tr("缺少基线", "Missing base"))?
        .to_owned();
    let name = lines.next().unwrap_or("Shelf").to_owned();

    let raw_files = fs::read(dir.join(FILES_FILE)).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    let mut iter = raw_files
        .strip_suffix(b"\0")
        .unwrap_or(&raw_files)
        .split(|&b| b == 0);
    if !raw_files.is_empty() {
        while let Some(status) = iter.next() {
            let patch_file = iter.next().ok_or(tr("缺少补丁名", "Missing patch name"))?;
            let path = iter.next().ok_or(tr("缺少文件路径", "Missing file path"))?;
            let patch_name = String::from_utf8_lossy(patch_file).into_owned();
            verify_single_component(&patch_name, tr("补丁文件名", "patch file name"))?;
            files.push(ShelfFile {
                status: String::from_utf8_lossy(status).into_owned(),
                patch_file: patch_name,
                path: PathBuf::from(os_string(path)?),
            });
        }
    }
    Ok(ShelfEntry {
        id,
        name,
        created_at_secs,
        branch,
        base_oid,
        files,
    })
}

fn verify_single_component(name: &str, label: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(if is_zh() {
            format!("无效的 {label}")
        } else {
            format!("Invalid {label}")
        });
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(if is_zh() {
            format!("无效的 {label}")
        } else {
            format!("Invalid {label}")
        }),
    }
}

fn verify_relative_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err(tr("文件路径为空", "The file path is empty").into());
    }
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err(tr(
                "文件路径必须位于工作树内",
                "The file path must be inside the worktree",
            )
            .into());
        }
    }
    Ok(())
}

fn run_input(command: &mut Command, input: &[u8]) -> Result<Output, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .git_spawn()
        .map_err(|e| {
            if is_zh() {
                format!("无法启动 Git（{e}）")
            } else {
                format!("Could not start Git ({e})")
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
            format!("等待 Git 执行失败（{e}）")
        } else {
            format!("Waiting for Git failed ({e})")
        }
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn operation_details(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.trim().to_owned()
}
