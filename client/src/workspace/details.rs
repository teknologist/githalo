use super::*;
use crate::i18n::is_zh;
use crate::{history, project_files};

impl Workspace {
    pub(super) fn select(&mut self, id: Option<WorktreeId>, force: bool) {
        if id.is_some_and(|key| self.repo(key).is_none()) || (!force && self.selected == id) {
            return;
        }
        self.selected = id;
        self.active_linked = None;
        self.reload_active_context(true);
        self.maybe_auto_fetch_selected();
    }

    /// 无感切入或退出关联工作树（`Some(path)` 切入，`None` 返回当前所属已注册仓库）。
    pub(super) fn select_linked_worktree(&mut self, path: Option<PathBuf>) {
        let Some(owner) = self.selected.and_then(|id| self.repo(id)).cloned() else {
            return;
        };
        match path {
            None => {
                if self.active_linked.take().is_some() {
                    self.reload_active_context(false);
                }
            }
            Some(raw_path) => {
                let canonical = raw_path.canonicalize().unwrap_or(raw_path);
                if canonical == owner.target.root {
                    if self.active_linked.take().is_some() {
                        self.reload_active_context(false);
                    }
                    return;
                }
                if self
                    .active_linked
                    .as_ref()
                    .is_some_and(|w| w.owner_id == owner.target.id && w.target.root == canonical)
                {
                    return;
                }
                let cached = self
                    .repo_ops
                    .worktrees
                    .as_ref()
                    .filter(|(t, _)| t.id == owner.target.id)
                    .and_then(|(_, list)| list.iter().find(|w| w.path == canonical));
                let branch = cached
                    .map(|w| {
                        if let Some(b) = w.branch.as_deref().filter(|b| !b.is_empty()) {
                            b.to_owned()
                        } else if w.detached {
                            w.head_oid
                                .as_deref()
                                .map(|oid| oid.chars().take(8).collect::<String>())
                                .unwrap_or_else(|| "detached".to_owned())
                        } else {
                            "—".to_owned()
                        }
                    })
                    .unwrap_or_else(|| "—".to_owned());
                let name = canonical
                    .file_name()
                    .unwrap_or(canonical.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                // 使用高位标记区分派生关联工作树与 SQLite 自增 path_revision，防止本地缓存和提交校验冲突。
                let revision = self.next_id() | (1u64 << 63);
                self.active_linked = Some(ActiveLinkedWorktree {
                    owner_id: owner.target.id,
                    target: WorktreeTarget {
                        id: owner.target.id,
                        root: canonical,
                        path_revision: revision,
                    },
                    name,
                    branch,
                    upstream: None,
                    upstream_is_local: false,
                    counts: None,
                    issue: None,
                    loading: true,
                    snapshot: None,
                });
                self.reload_active_context(false);
                self.load_active_linked_status();
            }
        }
    }

    pub(super) fn reload_active_context(&mut self, reset_worktrees: bool) {
        self.history_request = self.next_id();
        self.latest_history_request
            .store(self.history_request, Ordering::Relaxed);
        self.changes_request = self.next_id();
        self.latest_changes_request
            .store(self.changes_request, Ordering::Relaxed);
        self.commit_refs_request = self.next_id();
        self.latest_commit_refs_request
            .store(self.commit_refs_request, Ordering::Relaxed);
        let cancel_bg = self.next_id();
        self.latest_branches_request
            .store(cancel_bg, Ordering::Relaxed);
        self.latest_working_changes_request
            .store(cancel_bg, Ordering::Relaxed);
        self.latest_stashes_request
            .store(cancel_bg, Ordering::Relaxed);
        self.latest_shelves_request
            .store(cancel_bg, Ordering::Relaxed);
        self.latest_cherry_pick_state_request
            .store(cancel_bg, Ordering::Relaxed);
        self.latest_repo_op_states_request
            .store(cancel_bg, Ordering::Relaxed);
        self.latest_active_linked_status_request
            .store(cancel_bg, Ordering::Relaxed);
        if reset_worktrees {
            self.latest_worktrees_request
                .store(cancel_bg, Ordering::Relaxed);
            self.latest_worktrees_metrics_request
                .store(cancel_bg, Ordering::Relaxed);
        }
        self.close_diff();
        self.selected_commit = None;
        self.selected_commits.clear();
        self.selection_anchor = None;
        self.selected_commit_bodies.clear();
        self.selected_commit_refs.clear();
        self.commit_refs_loading = false;
        self.commits.clear();
        self.branch_filter = Some("HEAD".to_owned());
        self.history_limit = history::RECENT_LIMIT;
        self.changes.clear();
        self.changes_contiguous = true;
        self.parent_changes.clear();
        self.selected_file_parent = None;
        self.history_loading = false;
        self.changes_loading = false;
        self.expanded_dirs.clear();
        self.dir_requests.clear();
        self.project_status_request = self.next_id();
        self.project_file_requests.clear();
        self.project_blame_requests.clear();
        self.project_gutter_requests.clear();
        self.dirs.clear();
        self.tree.clear();
        self.tree_version = self.tree_version.wrapping_add(1);
        self.project_git_status.clear();
        self.open_project_files.clear();
        self.active_project_file = None;
        self.tree_loading = false;
        self.message = None;
        self.reset_daily();
        self.stashes = StashState::default();
        self.cherry_pick = CherryPickState::default();
        if reset_worktrees {
            self.repo_ops.reset_for_worktree_switch();
        } else {
            self.repo_ops.reset_for_linked_switch();
        }
        self.shelves = ShelfState::default();
        if self.selected.is_some() {
            self.load_history();
            self.load_branches();
            self.load_cherry_pick_state();
            self.load_repo_op_states();
            if self.panel == Panel::ProjectFiles {
                self.load_dir(PathBuf::new());
                self.load_project_git_status();
            }
            self.load_working_changes();
            self.load_stashes();
            self.load_shelves();
            if reset_worktrees {
                self.load_worktrees(self.panel == Panel::Worktrees);
            }
        }
    }

    pub(super) fn load_history(&mut self) {
        let Some(target) = self.current_target() else {
            return;
        };
        let tag = self.next_id();
        let limit = self.history_limit;
        let filter = self.branch_filter.clone();
        self.history_request = tag;
        self.latest_history_request.store(tag, Ordering::Relaxed);
        self.history_loading = true;
        let latest = self.latest_history_request.clone();
        self.runtime.detail.run(move || {
            if latest.load(Ordering::Relaxed) != tag {
                return Event::History(tag, Ok(Vec::new()));
            }
            Event::History(
                tag,
                history::recent_for_branch(&target.root, limit, filter.as_deref()),
            )
        });
    }

    pub(super) fn apply_history(&mut self, result: Result<Vec<Commit>, String>) {
        self.history_loading = false;
        let commits = result.unwrap_or_else(|e| {
            self.message = Some(if is_zh() {
                format!("无法读取提交历史（{e}）")
            } else {
                format!("Could not read the commit history ({e})")
            });
            vec![]
        });
        let existing_set: std::collections::HashSet<&str> =
            commits.iter().map(|c| c.oid.as_str()).collect();
        let kept: Vec<String> = self
            .selected_commits
            .iter()
            .filter(|oid| existing_set.contains(oid.as_str()))
            .cloned()
            .collect();
        let prev_primary = self
            .selected_commit
            .as_ref()
            .filter(|oid| existing_set.contains(oid.as_str()))
            .cloned();
        let prev_anchor = self
            .selection_anchor
            .as_ref()
            .filter(|oid| existing_set.contains(oid.as_str()))
            .cloned();
        self.commits = commits;
        if !kept.is_empty() {
            let primary = prev_primary.or_else(|| kept.first().cloned());
            let anchor = prev_anchor.or_else(|| primary.clone());
            let same_selection = self.selected_commits == kept && self.selected_commit == primary;
            if !same_selection || (self.changes.is_empty() && !self.changes_loading) {
                self.select_commits(&kept, primary.as_deref(), anchor.as_deref());
            }
        } else if let Some(oid) =
            prev_primary.or_else(|| self.commits.first().map(|c| c.oid.clone()))
        {
            self.select_commit(&oid);
        } else {
            self.selected_commit = None;
            self.selected_commits.clear();
            self.selection_anchor = None;
            self.selected_commit_bodies.clear();
            self.selected_commit_refs.clear();
            self.commit_refs_request = self.next_id();
            self.latest_commit_refs_request
                .store(self.commit_refs_request, Ordering::Relaxed);
            self.commit_refs_loading = false;
            self.changes_request = self.next_id();
            self.latest_changes_request
                .store(self.changes_request, Ordering::Relaxed);
            self.changes_loading = false;
            self.changes.clear();
            self.changes_contiguous = true;
            self.parent_changes.clear();
            self.selected_file_parent = None;
            self.close_diff();
        }
    }

    pub(super) fn select_commit(&mut self, oid: &str) {
        self.select_commits(&[oid.to_owned()], Some(oid), Some(oid));
    }

    pub(super) fn select_commits(
        &mut self,
        oids: &[String],
        primary: Option<&str>,
        anchor: Option<&str>,
    ) {
        let Some(root) = self.current_target().map(|t| t.root) else {
            return;
        };
        let requested: std::collections::HashSet<&str> = oids.iter().map(String::as_str).collect();
        // Normalize selection into log order (newest -> oldest) and drop unknown OIDs.
        let ordered: Vec<String> = self
            .commits
            .iter()
            .filter(|c| requested.contains(c.oid.as_str()))
            .map(|c| c.oid.clone())
            .collect();
        if ordered.is_empty() {
            return;
        }
        let next_primary = primary
            .filter(|p| ordered.iter().any(|o| o == p))
            .map(str::to_owned)
            .or_else(|| ordered.first().cloned());
        let next_anchor = anchor
            .filter(|a| self.commits.iter().any(|c| c.oid == *a))
            .map(str::to_owned)
            .or_else(|| next_primary.clone());
        let same_selection = self.selected_commits == ordered;
        if !same_selection {
            self.close_diff();
            self.changes.clear();
            self.parent_changes.clear();
            self.selected_commit_bodies.clear();
            self.selected_commit_refs.clear();
            self.changes_contiguous = true;
        }
        self.selected_commit = next_primary;
        self.selected_commits = ordered.clone();
        self.selection_anchor = next_anchor;
        self.message = None;
        let tag = self.next_id();
        self.changes_request = tag;
        self.latest_changes_request.store(tag, Ordering::Relaxed);
        self.changes_loading = !same_selection || self.changes.is_empty();
        let changes_root = root.clone();
        let changes_oids = ordered.clone();
        let include_parents = self.show_changes_to_parents;
        let latest_changes = self.latest_changes_request.clone();
        self.runtime.detail.run(move || {
            if latest_changes.load(Ordering::Relaxed) != tag {
                return Event::Changes(tag, Ok(CommitChangesBundle::default()));
            }
            Event::Changes(
                tag,
                history::changed_files_for_commits_with_parents(
                    &changes_root,
                    &changes_oids,
                    include_parents,
                ),
            )
        });

        let refs_tag = self.next_id();
        self.commit_refs_request = refs_tag;
        self.latest_commit_refs_request
            .store(refs_tag, Ordering::Relaxed);
        if ordered.len() == 1 {
            self.commit_refs_loading = !same_selection || self.selected_commit_refs.is_empty();
            let single_oid = ordered[0].clone();
            let latest_refs = self.latest_commit_refs_request.clone();
            self.runtime.prefetch.run(move || {
                if latest_refs.load(Ordering::Relaxed) != refs_tag {
                    return Event::CommitRefs(refs_tag, Ok(Vec::new()));
                }
                Event::CommitRefs(refs_tag, history::containing_refs(&root, &single_oid))
            });
        } else {
            self.commit_refs_loading = false;
            self.selected_commit_refs.clear();
        }
    }

    pub(super) fn apply_commit_refs(&mut self, result: Result<Vec<CommitRef>, String>) {
        self.commit_refs_loading = false;
        match result {
            Ok(refs) => self.selected_commit_refs = refs,
            Err(_) => self.selected_commit_refs.clear(),
        }
    }

    pub(super) fn apply_changes(&mut self, result: Result<CommitChangesBundle, String>) {
        self.changes_loading = false;
        match result {
            Ok(bundle) => {
                self.changes = bundle.files;
                self.selected_commit_bodies = bundle.bodies;
                self.changes_contiguous = bundle.contiguous;
                self.parent_changes = bundle.parent_groups;
            }
            Err(e) => {
                self.changes.clear();
                self.selected_commit_bodies.clear();
                self.changes_contiguous = true;
                self.parent_changes.clear();
                self.message = Some(if is_zh() {
                    format!("无法读取所选提交的变更（{e}）")
                } else {
                    format!("Could not read the changes of the selected commit ({e})")
                });
            }
        }
    }

    pub(super) fn set_show_changes_to_parents(&mut self, show: bool) {
        if self.show_changes_to_parents == show {
            return;
        }
        self.show_changes_to_parents = show;
        if !show {
            self.parent_changes.clear();
            if self.selected_file_parent.is_some() {
                self.close_diff();
            }
            return;
        }
        if self.selected_commits.len() == 1 {
            let oid = self.selected_commits[0].clone();
            let primary = self.selected_commit.clone();
            let anchor = self.selection_anchor.clone();
            self.select_commits(&[oid], primary.as_deref(), anchor.as_deref());
        }
    }

    pub(super) fn select_file(&mut self, path: &Path) {
        let (Some(target), Some(file)) = (
            self.current_target(),
            self.changes.iter().find(|f| f.path == path).cloned(),
        ) else {
            return;
        };
        let oids = if !self.selected_commits.is_empty() {
            self.selected_commits.clone()
        } else if let Some(oid) = self.selected_commit.clone() {
            vec![oid]
        } else {
            return;
        };
        let same_target =
            self.selected_file.as_deref() == Some(path) && self.selected_file_parent.is_none();
        self.selected_file = Some(path.to_owned());
        self.selected_file_parent = None;
        if !same_target {
            self.diff = None;
        }
        self.diff_loading = true;
        let options = history::DiffQueryOptions {
            full_context: self.diff_full_context,
            ignore_whitespace: self.diff_ignore_whitespace,
        };
        let tag = self.next_id();
        self.patch_request = tag;
        self.latest_patch_request.store(tag, Ordering::Relaxed);
        let latest_patch = self.latest_patch_request.clone();
        self.runtime.detail.run(move || {
            if latest_patch.load(Ordering::Relaxed) != tag {
                return Event::Patch(tag, Ok(String::new()));
            }
            Event::Patch(
                tag,
                history::file_diff_for_commits_with_options(&target.root, &oids, &file, options),
            )
        });
    }

    pub(super) fn select_parent_file(&mut self, parent_oid: &str, path: &Path) {
        let Some(target) = self.current_target() else {
            return;
        };
        let Some(oid) = self.selected_commit.clone() else {
            return;
        };
        let Some(file) = self
            .parent_changes
            .iter()
            .find(|g| g.parent_oid == parent_oid)
            .and_then(|g| g.files.iter().find(|f| f.path == path))
            .cloned()
        else {
            return;
        };
        let same_target = self.selected_file.as_deref() == Some(path)
            && self.selected_file_parent.as_deref() == Some(parent_oid);
        self.selected_file = Some(path.to_owned());
        self.selected_file_parent = Some(parent_oid.to_owned());
        if !same_target {
            self.diff = None;
        }
        self.diff_loading = true;
        let options = history::DiffQueryOptions {
            full_context: self.diff_full_context,
            ignore_whitespace: self.diff_ignore_whitespace,
        };
        let tag = self.next_id();
        self.patch_request = tag;
        self.latest_patch_request.store(tag, Ordering::Relaxed);
        let latest_patch = self.latest_patch_request.clone();
        let parent = parent_oid.to_owned();
        self.runtime.detail.run(move || {
            if latest_patch.load(Ordering::Relaxed) != tag {
                return Event::Patch(tag, Ok(String::new()));
            }
            Event::Patch(
                tag,
                history::file_diff_to_parent_with_options(
                    &target.root,
                    &parent,
                    &oid,
                    &file,
                    options,
                ),
            )
        });
    }

    pub(super) fn close_diff(&mut self) {
        self.patch_request = self.next_id();
        self.latest_patch_request
            .store(self.patch_request, Ordering::Relaxed);
        self.selected_file = None;
        self.selected_file_parent = None;
        self.diff = None;
        self.diff_loading = false;
    }

    pub(super) fn load_dir(&mut self, relative: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        if self.dir_requests.contains_key(&relative) {
            return;
        }
        let tag = self.next_id();
        self.dir_requests.insert(relative.clone(), tag);
        self.tree_loading = true;
        self.runtime.detail.run(move || {
            let result = project_files::children(&target.root, &relative);
            Event::Directory(tag, relative, result)
        });
    }

    pub(super) fn reload_tree(&mut self) {
        self.dir_requests.clear();
        self.dirs.clear();
        self.tree.clear();
        self.tree_version = self.tree_version.wrapping_add(1);
        self.tree_loading = false;
        self.load_dir(PathBuf::new());
        self.load_project_git_status();
    }

    /// Re-read the root and currently expanded directories in place without clearing the visible tree.
    pub(super) fn refresh_tree_silently(&mut self) {
        if self.dirs.is_empty() {
            self.load_dir(PathBuf::new());
            self.load_project_git_status();
            return;
        }
        let mut to_reload: Vec<PathBuf> = vec![PathBuf::new()];
        to_reload.extend(self.expanded_dirs.iter().cloned());
        for rel in to_reload {
            self.dir_requests.remove(&rel);
            self.load_dir(rel);
        }
        self.load_project_git_status();
    }

    pub(super) fn load_project_git_status(&mut self) {
        let Some(target) = self.current_target() else {
            return;
        };
        let tag = self.next_id();
        self.project_status_request = tag;
        self.runtime
            .prefetch
            .run(move || Event::ProjectGitStatus(tag, project_files::git_status_map(&target.root)));
    }

    pub(super) fn collapse_all_dirs(&mut self) {
        self.expanded_dirs.clear();
        self.dir_requests.retain(|p, _| p.as_os_str().is_empty());
        self.dirs.retain(|p, _| p.as_os_str().is_empty());
        self.tree_loading = !self.dir_requests.is_empty();
        self.rebuild_tree();
    }

    pub(super) fn open_project_file(&mut self, path: PathBuf, force_reload: bool) {
        let Some(target) = self.current_target() else {
            return;
        };
        self.active_project_file = Some(path.clone());
        let already_loaded = self
            .open_project_files
            .iter()
            .find(|f| f.path == path)
            .is_some_and(|f| !f.loading && f.content.is_some() && f.error.is_none());
        if already_loaded && !force_reload {
            return;
        }
        if let Some(entry) = self.open_project_files.iter_mut().find(|f| f.path == path) {
            entry.loading = true;
            entry.error = None;
        } else {
            self.open_project_files.push(OpenProjectFile {
                path: path.clone(),
                loading: true,
                content: None,
                error: None,
                revision: 0,
                gutter_diff: GutterDiffMap::default(),
                inline_blame: None,
                inline_blame_loading: false,
            });
        }
        let request = self.next_id();
        self.project_file_requests.insert(path.clone(), request);
        self.runtime.detail.run(move || {
            let result = project_files::read_file(&target.root, &path);
            let skip_gutter = matches!(
                result,
                Ok(ProjectFileContent::Directory | ProjectFileContent::Binary { .. })
                    | Ok(ProjectFileContent::Text {
                        truncated: true,
                        ..
                    })
                    | Err(_)
            );
            let gutter = if skip_gutter {
                GutterDiffMap::default()
            } else {
                project_files::line_diff_markers(&target.root, &path).unwrap_or_default()
            };
            Event::ProjectFileLoaded {
                request,
                path,
                result,
                gutter,
            }
        });
    }

    /// Re-reads all currently open project files silently after a Git operation mutates the
    /// working tree (branch switch, pull, reset, rollback, stash pop, etc.).
    pub(super) fn reload_open_project_files_silently(&mut self) {
        let Some(target) = self.current_target() else {
            return;
        };
        let paths: Vec<PathBuf> = self
            .open_project_files
            .iter()
            .map(|f| f.path.clone())
            .collect();
        for path in paths {
            let request = self.next_id();
            self.project_file_requests.insert(path.clone(), request);
            let root = target.root.clone();
            self.runtime.prefetch.run(move || {
                let result = project_files::read_file(&root, &path);
                let skip_gutter = matches!(
                    result,
                    Ok(ProjectFileContent::Directory | ProjectFileContent::Binary { .. })
                        | Ok(ProjectFileContent::Text {
                            truncated: true,
                            ..
                        })
                        | Err(_)
                );
                let gutter = if skip_gutter {
                    GutterDiffMap::default()
                } else {
                    project_files::line_diff_markers(&root, &path).unwrap_or_default()
                };
                Event::ProjectFileLoaded {
                    request,
                    path,
                    result,
                    gutter,
                }
            });
        }
    }

    pub(super) fn load_project_file_blame(&mut self, path: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        if let Some(entry) = self.open_project_files.iter_mut().find(|f| f.path == path) {
            entry.inline_blame_loading = true;
        }
        let request = self.next_id();
        self.project_blame_requests.insert(path.clone(), request);
        self.runtime.detail.run(move || {
            let result = history::file_blame(&target.root, "HEAD", &path);
            Event::ProjectFileBlameLoaded {
                request,
                path,
                result,
            }
        });
    }

    pub(super) fn refresh_project_file_gutter(&mut self, path: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        let request = self.next_id();
        self.project_gutter_requests.insert(path.clone(), request);
        self.runtime.prefetch.run(move || {
            let gutter = project_files::line_diff_markers(&target.root, &path).unwrap_or_default();
            Event::ProjectFileGutterLoaded {
                request,
                path,
                gutter,
            }
        });
    }

    pub(super) fn activate_project_file(&mut self, path: Option<PathBuf>) {
        match path {
            None => self.active_project_file = None,
            Some(path) => {
                if self.open_project_files.iter().any(|f| f.path == path) {
                    self.active_project_file = Some(path);
                } else {
                    self.open_project_file(path, false);
                }
            }
        }
    }

    pub(super) fn close_project_file(&mut self, path: &Path) {
        self.project_file_requests.remove(path);
        self.project_blame_requests.remove(path);
        self.project_gutter_requests.remove(path);
        let Some(pos) = self.open_project_files.iter().position(|f| f.path == path) else {
            return;
        };
        self.open_project_files.remove(pos);
        if self.active_project_file.as_deref() == Some(path) {
            self.active_project_file = if pos < self.open_project_files.len() {
                Some(self.open_project_files[pos].path.clone())
            } else {
                self.open_project_files.last().map(|f| f.path.clone())
            };
        }
    }

    pub(super) fn save_project_file(&mut self, path: PathBuf, content: String) {
        let Some(target) = self.current_target() else {
            return;
        };
        if self.writing(target.id) {
            self.message = Some(
                crate::i18n::tr(
                    "当前仓库正在执行 Git 操作，请完成后再保存文件",
                    "A Git operation is running on this repository; save once it completes",
                )
                .to_owned(),
            );
            return;
        }
        let target_clone = target.clone();
        self.runtime.file_io.run(move || {
            let result = project_files::write_file(&target_clone.root, &path, &content)
                .map(|()| ProjectFileMutation::Saved { path, content });
            Event::ProjectFileMutated {
                target: target_clone,
                result,
            }
        });
    }

    pub(super) fn create_project_file(&mut self, path: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        if self.writing(target.id) {
            self.message = Some(
                crate::i18n::tr(
                    "当前仓库正在执行 Git 操作，请完成后再新建文件",
                    "A Git operation is running on this repository; try again once it completes",
                )
                .to_owned(),
            );
            return;
        }
        let target_clone = target.clone();
        self.runtime.file_io.run(move || {
            let result = project_files::create_file(&target_clone.root, &path)
                .map(|()| ProjectFileMutation::CreatedFile(path));
            Event::ProjectFileMutated {
                target: target_clone,
                result,
            }
        });
    }

    pub(super) fn create_project_dir(&mut self, path: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        if self.writing(target.id) {
            self.message = Some(
                crate::i18n::tr(
                    "当前仓库正在执行 Git 操作，请完成后再新建文件夹",
                    "A Git operation is running on this repository; try again once it completes",
                )
                .to_owned(),
            );
            return;
        }
        let target_clone = target.clone();
        self.runtime.file_io.run(move || {
            let result = project_files::create_dir(&target_clone.root, &path)
                .map(|()| ProjectFileMutation::CreatedDir(path));
            Event::ProjectFileMutated {
                target: target_clone,
                result,
            }
        });
    }

    pub(super) fn rename_project_entry(&mut self, from: PathBuf, to: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        if self.writing(target.id) {
            self.message = Some(
                crate::i18n::tr(
                    "当前仓库正在执行 Git 操作，请完成后再重命名",
                    "A Git operation is running on this repository; try again once it completes",
                )
                .to_owned(),
            );
            return;
        }
        let target_clone = target.clone();
        self.runtime.file_io.run(move || {
            let result = project_files::rename_entry(&target_clone.root, &from, &to)
                .map(|()| ProjectFileMutation::Renamed { from, to });
            Event::ProjectFileMutated {
                target: target_clone,
                result,
            }
        });
    }

    pub(super) fn delete_project_entry(&mut self, path: PathBuf) {
        let Some(target) = self.current_target() else {
            return;
        };
        if self.writing(target.id) {
            self.message = Some(
                crate::i18n::tr(
                    "当前仓库正在执行 Git 操作，请完成后再删除",
                    "A Git operation is running on this repository; try again once it completes",
                )
                .to_owned(),
            );
            return;
        }
        let target_clone = target.clone();
        self.runtime.file_io.run(move || {
            let result = project_files::delete_entry(&target_clone.root, &path)
                .map(|()| ProjectFileMutation::Deleted(path));
            Event::ProjectFileMutated {
                target: target_clone,
                result,
            }
        });
    }

    pub(super) fn apply_project_file_loaded(
        &mut self,
        path: PathBuf,
        result: Result<ProjectFileContent, String>,
        gutter: GutterDiffMap,
    ) {
        self.project_file_requests.remove(&path);
        let Some(entry) = self.open_project_files.iter_mut().find(|f| f.path == path) else {
            return;
        };
        entry.loading = false;
        entry.gutter_diff = gutter;
        match result {
            Ok(content) => {
                entry.content = Some(content);
                entry.error = None;
                entry.revision = entry.revision.saturating_add(1);
            }
            Err(err) => {
                entry.error = Some(err);
            }
        }
    }

    pub(super) fn apply_project_file_blame_loaded(
        &mut self,
        path: PathBuf,
        result: Result<Vec<BlameLine>, String>,
    ) {
        self.project_blame_requests.remove(&path);
        let Some(entry) = self.open_project_files.iter_mut().find(|f| f.path == path) else {
            return;
        };
        entry.inline_blame_loading = false;
        match result {
            Ok(lines) => {
                entry.inline_blame = Some(lines);
            }
            Err(err) => {
                self.message = Some(format!(
                    "{}（{err}）",
                    crate::i18n::tr("无法加载 Git Blame", "Failed to load Git Blame")
                ));
            }
        }
    }

    pub(super) fn apply_project_file_mutated(
        &mut self,
        target: WorktreeTarget,
        result: Result<ProjectFileMutation, String>,
    ) {
        if self.current_target().as_ref() != Some(&target) {
            if let Err(err) = result {
                self.message = Some(err);
            } else {
                self.start_dirty_check(target.id);
            }
            return;
        }
        match result {
            Ok(ProjectFileMutation::Saved { path, content }) => {
                let bytes = content.len() as u64;
                if let Some(entry) = self.open_project_files.iter_mut().find(|f| f.path == path) {
                    entry.content = Some(ProjectFileContent::Text {
                        content,
                        total_bytes: bytes,
                        truncated: false,
                    });
                    entry.error = None;
                    entry.loading = false;
                    entry.revision = entry.revision.saturating_add(1);
                }
                self.message = Some(format!(
                    "{}{}",
                    crate::i18n::tr("已保存文件：", "Saved file: "),
                    path.display()
                ));
                self.load_project_git_status();
                self.refresh_project_file_gutter(path.clone());
                self.load_working_changes();
            }
            Ok(ProjectFileMutation::CreatedFile(path)) => {
                // Ensure ancestor dirs are expanded so the newly created file is visible.
                let mut cur = path.parent();
                while let Some(parent) = cur {
                    if !parent.as_os_str().is_empty() {
                        self.expanded_dirs.insert(parent.to_path_buf());
                    }
                    cur = parent.parent();
                }
                self.message = Some(format!(
                    "{}{}",
                    crate::i18n::tr("已新建文件：", "Created file: "),
                    path.display()
                ));
                self.reload_tree();
                self.load_working_changes();
                self.open_project_file(path, true);
            }
            Ok(ProjectFileMutation::CreatedDir(path)) => {
                let mut cur = Some(path.as_path());
                while let Some(dir) = cur {
                    if !dir.as_os_str().is_empty() {
                        self.expanded_dirs.insert(dir.to_path_buf());
                    }
                    cur = dir.parent();
                }
                self.message = Some(format!(
                    "{}{}",
                    crate::i18n::tr("已新建文件夹：", "Created folder: "),
                    path.display()
                ));
                self.reload_tree();
                self.load_working_changes();
            }
            Ok(ProjectFileMutation::Renamed { from, to }) => {
                for open in &mut self.open_project_files {
                    if open.path == from {
                        open.path = to.clone();
                    } else if let Ok(suffix) = open.path.strip_prefix(&from) {
                        open.path = to.join(suffix);
                    }
                }
                if let Some(active) = &mut self.active_project_file {
                    if *active == from {
                        *active = to.clone();
                    } else if let Ok(suffix) = active.strip_prefix(&from) {
                        *active = to.join(suffix);
                    }
                }
                self.message = Some(format!(
                    "{}{} → {}",
                    crate::i18n::tr("已重命名：", "Renamed: "),
                    from.display(),
                    to.display()
                ));
                self.reload_tree();
                self.load_working_changes();
            }
            Ok(ProjectFileMutation::Deleted(path)) => {
                let to_close: Vec<PathBuf> = self
                    .open_project_files
                    .iter()
                    .filter(|f| f.path == path || f.path.starts_with(&path))
                    .map(|f| f.path.clone())
                    .collect();
                for p in to_close {
                    self.close_project_file(&p);
                }
                self.message = Some(format!(
                    "{}{}",
                    crate::i18n::tr("已删除：", "Deleted: "),
                    path.display()
                ));
                self.reload_tree();
                self.load_working_changes();
            }
            Err(err) => {
                self.message = Some(err);
            }
        }
    }

    pub(super) fn toggle_dir(&mut self, path: &Path) {
        if !self.tree.iter().any(|r| r.is_dir && r.path == path) {
            return;
        }
        if !self.expanded_dirs.remove(path) {
            self.expanded_dirs.insert(path.into());
            self.load_dir(path.to_owned());
        } else {
            self.dir_requests.retain(|p, _| !p.starts_with(path));
            self.dirs.retain(|p, _| !p.starts_with(path));
            self.tree_loading = !self.dir_requests.is_empty();
        }
        self.rebuild_tree();
    }

    pub(super) fn expand_project_dir(&mut self, path: &Path) {
        if !self.dirs.contains_key(Path::new("")) {
            self.load_dir(PathBuf::new());
        }
        let mut chain = Vec::new();
        let mut cur = PathBuf::new();
        for comp in path.components() {
            if let std::path::Component::Normal(part) = comp {
                cur.push(part);
                chain.push(cur.clone());
            }
        }
        for dir in chain {
            self.expanded_dirs.insert(dir.clone());
            if !self.dirs.contains_key(&dir) {
                self.load_dir(dir);
            }
        }
        self.rebuild_tree();
    }

    pub(super) fn apply_directory(
        &mut self,
        path: PathBuf,
        result: Result<Vec<ProjectEntry>, String>,
    ) {
        self.dir_requests.remove(&path);
        self.tree_loading = !self.dir_requests.is_empty();
        match result {
            Ok(entries) => {
                let next: Vec<_> = entries
                    .iter()
                    .filter(|e| e.is_dir && self.expanded_dirs.contains(&e.path))
                    .map(|e| e.path.clone())
                    .collect();
                self.dirs.insert(path, entries);
                for dir in next {
                    if !self.dirs.contains_key(&dir) {
                        self.load_dir(dir);
                    }
                }
            }
            Err(e) => {
                self.expanded_dirs.remove(&path);
                self.message = Some(e);
            }
        }
        self.rebuild_tree();
    }

    fn rebuild_tree(&mut self) {
        self.tree.clear();
        self.tree_version = self.tree_version.wrapping_add(1);
        let Some(roots) = self.dirs.get(Path::new("")) else {
            return;
        };
        let mut stack: Vec<_> = roots.iter().rev().collect();
        while let Some(entry) = stack.pop() {
            let mut row = entry.clone();
            row.expanded = row.is_dir && self.expanded_dirs.contains(&row.path);
            if row.expanded
                && let Some(children) = self.dirs.get(&row.path)
            {
                stack.extend(children.iter().rev());
            }
            self.tree.push(row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_patch_completion_does_not_restore_the_previous_worktree_diff() {
        let temp = tempfile::tempdir().unwrap();
        let (mut ws, _updates) = Workspace::new(temp.path().join("workspace.sqlite3"));
        let first = WorktreeId::new(1).unwrap();
        let second = WorktreeId::new(2).unwrap();
        for (id, name) in [(first, "first"), (second, "second")] {
            ws.repos.push(RepoRow::new(WorktreeTarget {
                id,
                root: temp.path().join(name),
                path_revision: 1,
            }));
        }

        ws.selected = Some(first);
        ws.selected_file = Some("README.md".into());
        ws.diff_loading = true;
        let old_request = ws.next_id();
        ws.patch_request = old_request;

        ws.dispatch(Action::Select(second));
        ws.apply(Update(Event::Patch(old_request, Ok("old patch".into()))));

        assert_eq!(ws.selected, Some(second));
        assert!(!ws.diff_loading);
        assert!(ws.selected_file.is_none());
        assert!(ws.diff.is_none());
    }
}
