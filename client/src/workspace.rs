//! Desktop-independent application state. Slow operations send tagged results back to the UI.
mod cherry_pick;
mod daily;
mod details;
mod repo_ops;
mod runtime;
mod shelves;
mod stashes;
mod status;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant, SystemTime};

const BACKGROUND_DIRTY_MAX_IN_FLIGHT: usize = 2;
const BACKGROUND_DIRTY_REFRESH_COOLDOWN: Duration = Duration::from_secs(15);

use crate::git::{self, FetchAllOutcome, FetchOutcome};
pub use crate::history::{
    BlameLine, ChangedFile, Commit, CommitChangesBundle, CommitRef, CommitRefKind,
    LocalCompareDiff, ParentChangesGroup,
};
pub use crate::nested::{
    DEFAULT_MAX_DEPTH, DEFAULT_MAX_DIRS, DiscoveredNestedRepo, NestedScanOutcome,
};
pub use crate::project_files::{
    FileGitStatus, GutterDiffHunk, GutterDiffKind, GutterDiffMap, ProjectEntry, ProjectFileContent,
};
pub use crate::registry::GroupId;
use crate::registry::{Registry, RegistryBoard, RegistryError};
pub use crate::worktree::WorktreeId;
use crate::worktree::{SyncSnapshot, UpstreamConfig, WorktreeTarget};
use async_channel::Receiver;
pub use cherry_pick::{CherryPickAction, CherryPickState};
pub use daily::{
    ActiveWrite, CommitReceipt, DailyAction, DailyReview, DailyState, ReviewKind, WriteKind,
};
pub use repo_ops::{FileInspectData, RepoOpAction, RepoOpPreview, RepoOpsState};
use runtime::Runtime;
pub use shelves::{ShelfAction, ShelfState};
pub use stashes::{StashAction, StashState};
pub use status::{BatchFetchProgress, RepoRow};

/// 后台定时自动 Fetch 的运行参数（由桌面配置同步注入）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AutoFetchConfig {
    pub interval: crate::i18n::AutoFetchInterval,
    pub scope: crate::i18n::AutoFetchScope,
}

impl Default for AutoFetchConfig {
    fn default() -> Self {
        Self {
            // 无头 `Workspace::new` 默认关闭，由桌面壳层启动时按用户偏好显式启用，避免影响已有集成测试。
            interval: crate::i18n::AutoFetchInterval::Off,
            scope: crate::i18n::AutoFetchScope::ActiveRepo,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Panel {
    Repositories,
    ProjectFiles,
    Commit,
    Worktrees,
    Stash,
}

/// 当前正在无感切入查看/操作的关联工作树状态（不强行注册进 SQLite 仓库列表）。
#[derive(Clone, Debug)]
pub struct ActiveLinkedWorktree {
    pub owner_id: WorktreeId,
    pub target: WorktreeTarget,
    pub name: String,
    pub branch: String,
    pub upstream: Option<String>,
    pub upstream_is_local: bool,
    pub counts: Option<crate::worktree::SyncCounts>,
    pub issue: Option<String>,
    pub loading: bool,
    pub snapshot: Option<SyncSnapshot>,
}

#[derive(Clone, Debug)]
pub struct GroupView {
    pub id: Option<GroupId>,
    pub name: String,
    pub expanded: bool,
    pub members: Vec<WorktreeId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NestedChildrenView {
    pub expanded: bool,
    pub children: Vec<WorktreeId>,
}

/// Summary of how many registrations will be removed by a destructive catalog action.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RemovalImpact {
    pub top_level: usize,
    pub nested: usize,
    pub kept_in_other_groups: usize,
}

impl RemovalImpact {
    pub const fn total_removed(self) -> usize {
        self.top_level + self.nested
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerDiscovery {
    pub container: PathBuf,
    pub folder_name: String,
    pub group: Option<GroupId>,
    pub repos: Vec<DiscoveredNestedRepo>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NestedAdoptMode {
    UnderParent,
    NewGroup(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenProjectFile {
    pub path: PathBuf,
    pub loading: bool,
    pub content: Option<ProjectFileContent>,
    pub error: Option<String>,
    pub revision: u64,
    pub gutter_diff: GutterDiffMap,
    pub inline_blame: Option<Vec<BlameLine>>,
    pub inline_blame_loading: bool,
}

#[derive(Clone, Debug)]
pub enum Action {
    Daily(DailyAction),
    Stash(Box<StashAction>),
    CherryPick(Box<CherryPickAction>),
    RepoOp(Box<RepoOpAction>),
    Shelf(Box<ShelfAction>),
    Select(WorktreeId),
    SelectLinkedWorktree(Option<PathBuf>),
    ShowPanel(Panel),
    ToggleGroup(Option<GroupId>),
    /// 仅刷新当前分支上游跟踪引用的轻量获取（供分组批量同步与既有状态回归测试使用）。
    RefreshRepo(WorktreeId),
    /// 获取仓库全部远端的所有分支更新与标签（`git fetch --prune`），拉取同事新推送分支。
    FetchRepo(WorktreeId),
    RefreshGroup(Option<GroupId>),
    /// Cancels any queued repositories remaining in the active group/nested batch fetch.
    CancelBatchFetch,
    /// Lightweight refresh on window activation: refreshes active repo details and checks
    /// expanded/visible repositories via `.git` fingerprints while marking collapsed ones stale.
    RefreshActive,
    /// 同步桌面端自动 Fetch 间隔与范围设置。
    ConfigureAutoFetch(AutoFetchConfig),
    /// 触发一次到期检查并静默调度自动 Fetch（由桌面定时心跳或窗口重新激活发起）。
    AutoFetchTick {
        reset_stale_backoff: bool,
    },
    Reload,
    AddRepo {
        path: PathBuf,
        group: Option<GroupId>,
    },
    AddRepos {
        paths: Vec<PathBuf>,
        group: Option<GroupId>,
    },
    RemoveRepo(WorktreeId),
    RemoveRepoWithNested {
        id: WorktreeId,
        remove_nested: bool,
    },
    RepairRepo {
        id: WorktreeId,
        path: PathBuf,
    },
    CreateGroup(String),
    RenameGroup {
        id: GroupId,
        name: String,
    },
    DeleteGroup(GroupId),
    DeleteGroupWithRepos(GroupId),
    ClearGroup(Option<GroupId>),
    AddMember {
        id: WorktreeId,
        group: GroupId,
    },
    RemoveMember {
        id: WorktreeId,
        group: GroupId,
    },
    MoveMember {
        id: WorktreeId,
        from: GroupId,
        to: GroupId,
    },
    SelectCommit(String),
    SelectCommits {
        oids: Vec<String>,
        primary: Option<String>,
        anchor: Option<String>,
    },
    SetBranchFilter(Option<String>),
    SetShowChangesToParents(bool),
    LoadMoreHistory,
    SelectFile(PathBuf),
    SelectParentFile {
        parent_oid: String,
        path: PathBuf,
    },
    CloseDiff,
    SetDiffFullContext(bool),
    SetDiffIgnoreWhitespace(bool),
    ToggleDir(PathBuf),
    ExpandProjectDir(PathBuf),
    ReloadProjectTree,
    CollapseAllProjectDirs,
    OpenProjectFile(PathBuf),
    ReloadProjectFile(PathBuf),
    LoadProjectFileBlame(PathBuf),
    ActivateProjectFile(Option<PathBuf>),
    CloseProjectFile(PathBuf),
    SaveProjectFile {
        path: PathBuf,
        content: String,
    },
    CreateProjectFile(PathBuf),
    CreateProjectDir(PathBuf),
    RenameProjectEntry {
        from: PathBuf,
        to: PathBuf,
    },
    DeleteProjectEntry(PathBuf),
    ToggleNested(WorktreeId),
    ScanNested(WorktreeId),
    AdoptNested {
        parent: WorktreeId,
        paths: Vec<PathBuf>,
        mode: NestedAdoptMode,
    },
    DismissNested {
        parent: WorktreeId,
        paths: Vec<PathBuf>,
    },
    DetachNested {
        parent: WorktreeId,
        child: WorktreeId,
    },
    RefreshWithNested(WorktreeId),
    ImportContainerRepos {
        paths: Vec<PathBuf>,
        new_group_name: Option<String>,
        group: Option<GroupId>,
    },
    ClearContainerDiscovery,
    ScanUnscannedDirty,
    ClearMessage,
}

// Only the originating worker can construct a result. Consumers feed it back to apply().
pub struct Update(Event);

enum Event {
    Daily(Box<daily::DailyEvent>),
    Stash(Box<stashes::StashEvent>),
    CherryPick(Box<cherry_pick::CherryPickEvent>),
    RepoOp(Box<repo_ops::RepoOpEvent>),
    Shelf(Box<shelves::ShelfEvent>),
    Board {
        board: RegistryBoard,
        reload: bool,
        notice: Option<String>,
    },
    Error(String),
    Status {
        snapshot: SyncSnapshot,
        common: Option<PathBuf>,
        stamp: Option<git::RepoStateStamp>,
        linked_worktree_count: usize,
    },
    ActiveLinkedStatus {
        request: u64,
        target: WorktreeTarget,
        snapshot: SyncSnapshot,
    },
    StatusUnchanged {
        target: WorktreeTarget,
    },
    DirtyCount {
        target: WorktreeTarget,
        result: Result<git::LocalChangesCount, String>,
    },
    Noop,
    Fetched {
        before: SyncSnapshot,
        common: Option<PathBuf>,
        result: Result<FetchOutcome, String>,
        at: SystemTime,
        silent: bool,
    },
    FetchedAll {
        before: SyncSnapshot,
        common: Option<PathBuf>,
        result: Result<FetchAllOutcome, String>,
        at: SystemTime,
        silent: bool,
    },
    FetchCancelled {
        target: WorktreeTarget,
    },
    FetchTime {
        target: WorktreeTarget,
        config: UpstreamConfig,
        tracking: OsString,
        at: Option<SystemTime>,
        comparison: Option<(OsString, crate::registry::HistoricalCounts)>,
    },
    History(u64, Result<Vec<Commit>, String>),
    Changes(u64, Result<CommitChangesBundle, String>),
    CommitRefs(u64, Result<Vec<CommitRef>, String>),
    Patch(u64, Result<String, String>),
    Directory(u64, PathBuf, Result<Vec<ProjectEntry>, String>),
    ProjectGitStatus(u64, BTreeMap<PathBuf, FileGitStatus>),
    ProjectFileLoaded {
        request: u64,
        path: PathBuf,
        result: Result<ProjectFileContent, String>,
        gutter: GutterDiffMap,
    },
    ProjectFileBlameLoaded {
        request: u64,
        path: PathBuf,
        result: Result<Vec<BlameLine>, String>,
    },
    ProjectFileGutterLoaded {
        request: u64,
        path: PathBuf,
        gutter: GutterDiffMap,
    },
    ProjectFileMutated {
        target: WorktreeTarget,
        result: Result<ProjectFileMutation, String>,
    },
    NestedScan {
        target: WorktreeTarget,
        outcome: NestedScanOutcome,
        manual: bool,
    },
    ContainerScan {
        container: PathBuf,
        group: Option<GroupId>,
        outcome: NestedScanOutcome,
    },
}

enum ProjectFileMutation {
    Saved { path: PathBuf, content: String },
    CreatedFile(PathBuf),
    CreatedDir(PathBuf),
    Renamed { from: PathBuf, to: PathBuf },
    Deleted(PathBuf),
}

pub struct Workspace {
    pub daily: DailyState,
    pub stashes: StashState,
    pub cherry_pick: CherryPickState,
    pub repo_ops: RepoOpsState,
    pub shelves: ShelfState,
    pub last_commit: Option<CommitReceipt>,
    writes: BTreeMap<WorktreeId, daily::WriteRecord>,
    batch_fetch: Option<status::BatchFetchTracker>,
    pub ready: bool,
    pub board_version: u64,
    pub groups: Vec<GroupView>,
    pub repos: Vec<RepoRow>,
    pub nested: BTreeMap<WorktreeId, NestedChildrenView>,
    dismissed_nested: BTreeMap<WorktreeId, BTreeSet<PathBuf>>,
    pub discovered_nested: BTreeMap<WorktreeId, Vec<DiscoveredNestedRepo>>,
    pub scanning_nested: BTreeSet<WorktreeId>,
    scanned_nested: BTreeSet<(WorktreeId, u64)>,
    background_dirty_queue: VecDeque<WorktreeId>,
    background_dirty_queued: BTreeSet<WorktreeId>,
    background_dirty_in_flight: BTreeSet<WorktreeId>,
    last_background_dirty_sweep: Option<Instant>,
    auto_fetch: AutoFetchConfig,
    auto_fetch_armed: bool,
    auto_fetch_records: BTreeMap<WorktreeId, status::AutoFetchRecord>,
    auto_fetch_queue: VecDeque<status::AutoFetchJob>,
    auto_fetch_queued: BTreeSet<WorktreeId>,
    auto_fetch_in_flight: BTreeMap<WorktreeId, status::AutoFetchFlight>,
    pub container_discovery: Option<ContainerDiscovery>,
    pub selected: Option<WorktreeId>,
    pub active_linked: Option<ActiveLinkedWorktree>,
    pub panel: Panel,
    pub commits: Vec<Commit>,
    pub branch_filter: Option<String>,
    pub history_limit: usize,
    pub selected_commit: Option<String>,
    pub selected_commits: Vec<String>,
    pub selection_anchor: Option<String>,
    pub selected_commit_bodies: BTreeMap<String, String>,
    pub selected_commit_refs: Vec<CommitRef>,
    pub commit_refs_loading: bool,
    pub changes: Vec<ChangedFile>,
    pub changes_contiguous: bool,
    pub show_changes_to_parents: bool,
    pub parent_changes: Vec<ParentChangesGroup>,
    pub selected_file: Option<PathBuf>,
    pub selected_file_parent: Option<String>,
    pub diff: Option<String>,
    pub diff_full_context: bool,
    pub diff_ignore_whitespace: bool,
    pub tree: Vec<ProjectEntry>,
    pub tree_version: u64,
    pub project_git_status: BTreeMap<PathBuf, FileGitStatus>,
    pub open_project_files: Vec<OpenProjectFile>,
    pub active_project_file: Option<PathBuf>,
    pub message: Option<String>,
    pub history_loading: bool,
    pub changes_loading: bool,
    pub diff_loading: bool,
    pub tree_loading: bool,
    sequence: u64,
    history_request: u64,
    changes_request: u64,
    commit_refs_request: u64,
    patch_request: u64,
    latest_history_request: Arc<AtomicU64>,
    latest_changes_request: Arc<AtomicU64>,
    latest_commit_refs_request: Arc<AtomicU64>,
    latest_patch_request: Arc<AtomicU64>,
    latest_branches_request: Arc<AtomicU64>,
    latest_working_changes_request: Arc<AtomicU64>,
    latest_stashes_request: Arc<AtomicU64>,
    latest_shelves_request: Arc<AtomicU64>,
    latest_cherry_pick_state_request: Arc<AtomicU64>,
    latest_repo_op_states_request: Arc<AtomicU64>,
    latest_worktrees_request: Arc<AtomicU64>,
    latest_worktrees_metrics_request: Arc<AtomicU64>,
    latest_active_linked_status_request: Arc<AtomicU64>,
    dir_requests: BTreeMap<PathBuf, u64>,
    project_status_request: u64,
    project_file_requests: BTreeMap<PathBuf, u64>,
    project_blame_requests: BTreeMap<PathBuf, u64>,
    project_gutter_requests: BTreeMap<PathBuf, u64>,
    dirs: BTreeMap<PathBuf, Vec<ProjectEntry>>,
    expanded_dirs: BTreeSet<PathBuf>,
    runtime: Runtime,
}

pub fn database_path() -> PathBuf {
    std::env::var_os("GITHALO_DB")
        .or_else(|| std::env::var_os("GIT_CLIENT_DB"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("githalo")
                .join("workspace.sqlite3")
        })
}

pub fn format_fetch_time(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

impl Workspace {
    pub fn new(db_path: PathBuf) -> (Self, Receiver<Update>) {
        let (runtime, events) = Runtime::new(db_path);
        (
            Self {
                daily: DailyState::default(),
                stashes: StashState::default(),
                cherry_pick: CherryPickState::default(),
                repo_ops: RepoOpsState::default(),
                shelves: ShelfState::default(),
                last_commit: None,
                writes: BTreeMap::new(),
                batch_fetch: None,
                ready: false,
                board_version: 0,
                groups: vec![],
                repos: vec![],
                nested: BTreeMap::new(),
                dismissed_nested: BTreeMap::new(),
                discovered_nested: BTreeMap::new(),
                scanning_nested: BTreeSet::new(),
                scanned_nested: BTreeSet::new(),
                background_dirty_queue: VecDeque::new(),
                background_dirty_queued: BTreeSet::new(),
                background_dirty_in_flight: BTreeSet::new(),
                last_background_dirty_sweep: None,
                auto_fetch: AutoFetchConfig::default(),
                auto_fetch_armed: false,
                auto_fetch_records: BTreeMap::new(),
                auto_fetch_queue: VecDeque::new(),
                auto_fetch_queued: BTreeSet::new(),
                auto_fetch_in_flight: BTreeMap::new(),
                container_discovery: None,
                selected: None,
                active_linked: None,
                panel: Panel::Repositories,
                commits: vec![],
                branch_filter: Some("HEAD".to_owned()),
                history_limit: crate::history::RECENT_LIMIT,
                selected_commit: None,
                selected_commits: vec![],
                selection_anchor: None,
                selected_commit_bodies: BTreeMap::new(),
                selected_commit_refs: vec![],
                commit_refs_loading: false,
                changes: vec![],
                changes_contiguous: true,
                show_changes_to_parents: false,
                parent_changes: vec![],
                selected_file: None,
                selected_file_parent: None,
                diff: None,
                diff_full_context: false,
                diff_ignore_whitespace: false,
                tree: vec![],
                tree_version: 0,
                project_git_status: BTreeMap::new(),
                open_project_files: vec![],
                active_project_file: None,
                message: None,
                history_loading: false,
                changes_loading: false,
                diff_loading: false,
                tree_loading: false,
                sequence: 0,
                history_request: 0,
                changes_request: 0,
                commit_refs_request: 0,
                patch_request: 0,
                latest_history_request: Arc::new(AtomicU64::new(0)),
                latest_changes_request: Arc::new(AtomicU64::new(0)),
                latest_commit_refs_request: Arc::new(AtomicU64::new(0)),
                latest_patch_request: Arc::new(AtomicU64::new(0)),
                latest_branches_request: Arc::new(AtomicU64::new(0)),
                latest_working_changes_request: Arc::new(AtomicU64::new(0)),
                latest_stashes_request: Arc::new(AtomicU64::new(0)),
                latest_shelves_request: Arc::new(AtomicU64::new(0)),
                latest_cherry_pick_state_request: Arc::new(AtomicU64::new(0)),
                latest_repo_op_states_request: Arc::new(AtomicU64::new(0)),
                latest_worktrees_request: Arc::new(AtomicU64::new(0)),
                latest_worktrees_metrics_request: Arc::new(AtomicU64::new(0)),
                latest_active_linked_status_request: Arc::new(AtomicU64::new(0)),
                dir_requests: BTreeMap::new(),
                project_status_request: 0,
                project_file_requests: BTreeMap::new(),
                project_blame_requests: BTreeMap::new(),
                project_gutter_requests: BTreeMap::new(),
                dirs: BTreeMap::new(),
                expanded_dirs: BTreeSet::new(),
                runtime,
            },
            events,
        )
    }

    pub fn is_background_dirty_scanning(&self) -> bool {
        !self.background_dirty_queue.is_empty() || !self.background_dirty_in_flight.is_empty()
    }

    pub fn repo(&self, id: WorktreeId) -> Option<&RepoRow> {
        self.repo_index(id).map(|index| &self.repos[index])
    }

    /// Calculates which repositories (including exclusive nested children) would be removed
    /// when unregistering `id`.
    pub fn removal_impact_for_repo(
        &self,
        id: WorktreeId,
        remove_nested: bool,
    ) -> (RemovalImpact, Vec<WorktreeId>) {
        if self.repo(id).is_none() {
            return (RemovalImpact::default(), Vec::new());
        }
        let mut to_delete = BTreeSet::from([id]);
        if remove_nested {
            let grouped = self.custom_group_members(None);
            self.expand_exclusive_nested(&mut to_delete, &grouped);
        }
        let nested = to_delete.len().saturating_sub(1);
        (
            RemovalImpact {
                top_level: 1,
                nested,
                kept_in_other_groups: 0,
            },
            to_delete.into_iter().collect(),
        )
    }

    /// Calculates which repositories (including exclusive nested children) would be removed
    /// when deleting or clearing `group` (`None` refers to Ungrouped).
    pub fn removal_impact_for_group(
        &self,
        group: Option<GroupId>,
    ) -> (RemovalImpact, Vec<WorktreeId>) {
        let Some(members) = self
            .groups
            .iter()
            .find(|g| g.id == group)
            .map(|g| &g.members)
        else {
            return (RemovalImpact::default(), Vec::new());
        };
        if members.is_empty() {
            return (RemovalImpact::default(), Vec::new());
        }
        let remaining_grouped = self.custom_group_members(group);
        let mut to_delete: BTreeSet<WorktreeId> = if group.is_some() {
            members
                .iter()
                .copied()
                .filter(|id| !remaining_grouped.contains(id))
                .collect()
        } else {
            members.iter().copied().collect()
        };
        if group.is_some() && !to_delete.is_empty() {
            let (children_by_parent, parents_by_child) = self.nested_adjacency();
            let mut protected_queue = std::collections::VecDeque::new();
            for &id in &to_delete {
                if parents_by_child
                    .get(&id)
                    .is_some_and(|parents| parents.iter().any(|p| !to_delete.contains(p)))
                {
                    protected_queue.push_back(id);
                }
            }
            while let Some(id) = protected_queue.pop_front() {
                if !to_delete.remove(&id) {
                    continue;
                }
                if let Some(children) = children_by_parent.get(&id) {
                    for &child in children {
                        if to_delete.contains(&child) {
                            protected_queue.push_back(child);
                        }
                    }
                }
            }
        }
        let top_level = to_delete.len();
        let kept_in_other_groups = members.len().saturating_sub(top_level);
        self.expand_exclusive_nested(&mut to_delete, &remaining_grouped);
        let nested = to_delete.len().saturating_sub(top_level);
        (
            RemovalImpact {
                top_level,
                nested,
                kept_in_other_groups,
            },
            to_delete.into_iter().collect(),
        )
    }

    fn custom_group_members(&self, exclude: Option<GroupId>) -> BTreeSet<WorktreeId> {
        let mut members = BTreeSet::new();
        for group in &self.groups {
            if let Some(id) = group.id
                && Some(id) != exclude
            {
                members.extend(group.members.iter().copied());
            }
        }
        members
    }

    fn nested_adjacency(
        &self,
    ) -> (
        BTreeMap<WorktreeId, Vec<WorktreeId>>,
        BTreeMap<WorktreeId, Vec<WorktreeId>>,
    ) {
        let mut children_by_parent: BTreeMap<WorktreeId, Vec<WorktreeId>> = BTreeMap::new();
        let mut parents_by_child: BTreeMap<WorktreeId, Vec<WorktreeId>> = BTreeMap::new();
        for (&parent, entry) in &self.nested {
            let slot = children_by_parent.entry(parent).or_default();
            for &child in &entry.children {
                slot.push(child);
                parents_by_child.entry(child).or_default().push(parent);
            }
        }
        (children_by_parent, parents_by_child)
    }

    fn expand_exclusive_nested(
        &self,
        to_delete: &mut BTreeSet<WorktreeId>,
        grouped: &BTreeSet<WorktreeId>,
    ) {
        if to_delete.is_empty() {
            return;
        }
        let (children_by_parent, parents_by_child) = self.nested_adjacency();
        let mut queue: std::collections::VecDeque<WorktreeId> = to_delete.iter().copied().collect();
        while let Some(parent) = queue.pop_front() {
            let Some(children) = children_by_parent.get(&parent) else {
                continue;
            };
            for &child in children {
                if to_delete.contains(&child) || grouped.contains(&child) {
                    continue;
                }
                let referenced_elsewhere = parents_by_child
                    .get(&child)
                    .is_some_and(|parents| parents.iter().any(|p| !to_delete.contains(p)));
                if !referenced_elsewhere && to_delete.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }

    fn repo_mut(&mut self, id: WorktreeId) -> Option<&mut RepoRow> {
        self.repo_index(id).map(|index| &mut self.repos[index])
    }

    fn repo_index(&self, id: WorktreeId) -> Option<usize> {
        // Registry::board returns worktrees ordered by ID.
        self.repos
            .binary_search_by_key(&id, |repo| repo.target.id)
            .ok()
    }

    pub fn owner_target(&self) -> Option<WorktreeTarget> {
        self.selected
            .and_then(|id| self.repo(id))
            .map(|r| r.target.clone())
    }

    pub fn active_target(&self) -> Option<&WorktreeTarget> {
        if let Some(linked) = self
            .active_linked
            .as_ref()
            .filter(|w| Some(w.owner_id) == self.selected)
        {
            return Some(&linked.target);
        }
        self.selected
            .and_then(|id| self.repo(id))
            .map(|r| &r.target)
    }

    fn current_target(&self) -> Option<WorktreeTarget> {
        self.active_target().cloned()
    }

    pub fn active_branch(&self) -> Option<&str> {
        if let Some(linked) = self
            .active_linked
            .as_ref()
            .filter(|w| Some(w.owner_id) == self.selected)
        {
            return Some(linked.branch.as_str()).filter(|b| !b.is_empty() && *b != "—");
        }
        self.selected
            .and_then(|id| self.repo(id))
            .map(|r| r.branch.as_str())
            .filter(|b| !b.is_empty() && *b != "—")
    }

    pub fn active_sync_counts(
        &self,
    ) -> Option<(Option<crate::worktree::SyncCounts>, Option<&str>, bool)> {
        if let Some(linked) = self
            .active_linked
            .as_ref()
            .filter(|w| Some(w.owner_id) == self.selected)
        {
            return Some((linked.counts, linked.issue.as_deref(), false));
        }
        self.selected
            .and_then(|id| self.repo(id))
            .map(|r| (r.counts, r.issue.as_deref(), r.historical))
    }

    pub fn active_upstream(&self) -> Option<(&str, bool)> {
        if let Some(linked) = self
            .active_linked
            .as_ref()
            .filter(|w| Some(w.owner_id) == self.selected)
        {
            return linked
                .upstream
                .as_deref()
                .map(|u| (u, linked.upstream_is_local));
        }
        self.selected
            .and_then(|id| self.repo(id))
            .and_then(|r| r.upstream.as_deref().map(|u| (u, r.upstream_is_local)))
    }

    pub(super) fn bump_board_version(&mut self) {
        self.board_version = self.board_version.wrapping_add(1);
    }

    /// Returns the set of repositories currently visible in the sidebar (selected repo,
    /// members of expanded groups, and children of expanded nested parents inside them).
    fn visible_worktree_ids(&self) -> BTreeSet<WorktreeId> {
        let mut visible = BTreeSet::new();
        if let Some(selected) = self.selected {
            visible.insert(selected);
        }
        for group in &self.groups {
            if !group.expanded {
                continue;
            }
            for &member in &group.members {
                visible.insert(member);
                if let Some(nested) = self.nested.get(&member)
                    && nested.expanded
                {
                    visible.extend(nested.children.iter().copied());
                }
            }
        }
        visible
    }

    fn refresh_active_view(&mut self) {
        if self.selected.is_some() {
            self.load_history();
            self.load_branches();
            self.load_cherry_pick_state();
            self.load_repo_op_states();
            if self.panel == Panel::ProjectFiles {
                self.refresh_tree_silently();
            }
            self.load_working_changes();
            self.load_stashes();
            self.load_shelves();
            self.load_worktrees(self.panel == Panel::Worktrees);
            if self.active_linked.is_some() {
                self.load_active_linked_status();
            }
        }
        let visible = self.visible_worktree_ids();
        let selected = self.selected;
        let mut to_check = Vec::new();
        let mut collapsed_dirty = Vec::new();
        for row in &mut self.repos {
            let id = row.target.id;
            if visible.contains(&id) {
                to_check.push(id);
            } else {
                row.stale = true;
                row.dirty_stale = true;
                if Some(id) != selected {
                    collapsed_dirty.push(id);
                }
            }
        }
        // Prioritize the currently selected worktree first so its status settles immediately.
        if let Some(sel) = selected
            && let Some(pos) = to_check.iter().position(|&id| id == sel)
        {
            to_check.swap(0, pos);
        }
        for id in to_check {
            self.start_status_if_changed(id);
            // 当前选中仓已通过 `load_working_changes()` 同步精确改动数，无需重复扫描。
            if Some(id) != selected {
                self.start_dirty_check(id);
            }
        }
        if !collapsed_dirty.is_empty()
            && self
                .last_background_dirty_sweep
                .is_none_or(|prev| prev.elapsed() >= BACKGROUND_DIRTY_REFRESH_COOLDOWN)
        {
            self.last_background_dirty_sweep = Some(Instant::now());
            self.enqueue_background_dirty(collapsed_dirty, true);
        }
    }

    fn next_id(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    fn mutate(&mut self, op: impl FnOnce(&mut Registry) -> Result<(), String> + Send + 'static) {
        self.runtime.store(move |db| {
            op(db)?;
            Ok(Event::Board {
                board: db.board().map_err(|e| e.to_string())?,
                reload: false,
                notice: None,
            })
        })
    }

    fn edit_catalog(
        &mut self,
        op: impl FnOnce(&mut Registry) -> Result<(), RegistryError> + Send + 'static,
    ) {
        self.mutate(move |db| op(db).map_err(|e| e.to_string()));
    }

    pub fn dispatch(&mut self, action: Action) {
        match action {
            Action::Daily(action) => self.dispatch_daily(action),
            Action::Stash(action) => self.dispatch_stash(*action),
            Action::CherryPick(action) => self.dispatch_cherry_pick(*action),
            Action::RepoOp(action) => {
                if let RepoOpAction::AddRemote { target, .. }
                | RepoOpAction::SetRemoteUrl { target, .. }
                | RepoOpAction::RemoveRemote { target, .. } = action.as_ref()
                {
                    let ids = self.related_worktrees(target);
                    for id in ids {
                        if let Some(rec) = self.auto_fetch_records.get_mut(&id) {
                            rec.has_no_remotes = false;
                            rec.consecutive_failures = 0;
                            rec.next_allowed_at = Instant::now();
                        }
                    }
                }
                self.dispatch_repo_op(*action);
            }
            Action::Shelf(action) => self.dispatch_shelf(*action),
            Action::Select(id) => self.select(Some(id), false),
            Action::SelectLinkedWorktree(path) => self.select_linked_worktree(path),
            Action::ShowPanel(p) => {
                if self.panel != p {
                    self.cancel_review();
                    self.cancel_cherry_pick_preview();
                    self.cancel_repo_op_preview();
                    if self.panel == Panel::Stash {
                        self.stashes.suspend_reads();
                        self.shelves.suspend_reads();
                    }
                }
                self.panel = p;
                match p {
                    Panel::ProjectFiles => self.reload_tree(),
                    Panel::Commit => self.load_working_changes(),
                    Panel::Worktrees => self.load_worktrees(true),
                    Panel::Stash => {
                        self.load_stashes();
                        self.load_shelves();
                    }
                    Panel::Repositories => {}
                }
            }
            Action::ToggleGroup(id) => {
                let mut next_expanded = None;
                let mut to_refresh = Vec::new();
                if let Some(group) = self.groups.iter_mut().find(|g| g.id == id) {
                    group.expanded = !group.expanded;
                    next_expanded = Some(group.expanded);
                    if group.expanded {
                        for &member in &group.members {
                            to_refresh.push(member);
                            if let Some(nested) = self.nested.get(&member)
                                && nested.expanded
                            {
                                to_refresh.extend(nested.children.iter().copied());
                            }
                        }
                    }
                }
                if let Some(expanded) = next_expanded {
                    self.bump_board_version();
                    self.runtime.store(move |db| {
                        db.set_group_expanded(id, expanded)
                            .map_err(|e| e.to_string())?;
                        Ok(Event::Noop)
                    });
                    for repo_id in to_refresh {
                        if self
                            .repo(repo_id)
                            .is_some_and(|r| r.stale || !r.has_status())
                        {
                            self.start_status_if_changed(repo_id);
                        }
                        if Some(repo_id) != self.selected
                            && self
                                .repo(repo_id)
                                .is_some_and(|r| r.dirty_stale || r.local_changes.is_none())
                        {
                            self.start_dirty_check(repo_id);
                        }
                    }
                    // Trigger deferred automatic nested-repo scan for newly visible top-level members.
                    if expanded {
                        let nested_children: BTreeSet<WorktreeId> = self
                            .nested
                            .values()
                            .flat_map(|v| v.children.iter().copied())
                            .collect();
                        let candidates: Vec<WorktreeTarget> = self
                            .groups
                            .iter()
                            .find(|g| g.id == id)
                            .into_iter()
                            .flat_map(|g| g.members.iter().copied())
                            .filter(|member| !nested_children.contains(member))
                            .filter_map(|member| self.repo(member).map(|r| r.target.clone()))
                            .collect();
                        for target in candidates {
                            if self
                                .scanned_nested
                                .insert((target.id, target.path_revision))
                            {
                                self.start_nested_scan(target, false);
                            }
                        }
                    }
                } else {
                    self.edit_catalog(move |db| db.toggle_group_expanded(id));
                }
            }
            Action::RefreshRepo(id) => self.start_fetch(id),
            Action::FetchRepo(id) => self.start_fetch_all(id),
            Action::RefreshGroup(id) => {
                if let Some(group) = self.groups.iter().find(|g| g.id == id) {
                    let label = if id.is_none() {
                        crate::i18n::tr("未分组", "Ungrouped").to_owned()
                    } else {
                        group.name.clone()
                    };
                    let mut ids = Vec::with_capacity(group.members.len());
                    for &member in &group.members {
                        ids.push(member);
                        if let Some(nested) = self.nested.get(&member) {
                            ids.extend(nested.children.iter().copied());
                        }
                    }
                    self.start_batch_fetch(label, ids);
                }
            }
            Action::CancelBatchFetch => self.cancel_batch_fetch(),
            Action::RefreshActive => self.refresh_active_view(),
            Action::ConfigureAutoFetch(config) => self.configure_auto_fetch(config),
            Action::AutoFetchTick {
                reset_stale_backoff,
            } => self.auto_fetch_tick(reset_stale_backoff),
            Action::Reload => {
                for rec in self.auto_fetch_records.values_mut() {
                    rec.has_no_remotes = false;
                }
                self.runtime.store(|db| {
                    Ok(Event::Board {
                        board: db.board().map_err(|e| e.to_string())?,
                        reload: true,
                        notice: None,
                    })
                });
            }
            Action::CreateGroup(name) => {
                self.edit_catalog(move |db| db.create_group(&name).map(|_| ()))
            }
            Action::RenameGroup { id, name } => {
                self.edit_catalog(move |db| db.rename_group(id, &name))
            }
            Action::DeleteGroup(id) => self.edit_catalog(move |db| db.delete_group(id)),
            Action::DeleteGroupWithRepos(id) => {
                let (_, affected) = self.removal_impact_for_group(Some(id));
                if affected.iter().any(|repo_id| self.writing(*repo_id)) {
                    self.message = Some(
                        crate::i18n::tr(
                            "分组内有仓库正在执行 Git 操作，完成后可移除登记",
                            "A repository in this group is running a Git operation; try again once finished",
                        )
                        .to_owned(),
                    );
                    return;
                }
                self.edit_catalog(move |db| db.delete_group_with_repos(id).map(|_| ()));
            }
            Action::ClearGroup(group) => {
                let (_, affected) = self.removal_impact_for_group(group);
                if affected.iter().any(|repo_id| self.writing(*repo_id)) {
                    self.message = Some(
                        crate::i18n::tr(
                            "分组内有仓库正在执行 Git 操作，完成后可移除登记",
                            "A repository in this group is running a Git operation; try again once finished",
                        )
                        .to_owned(),
                    );
                    return;
                }
                self.edit_catalog(move |db| db.clear_group(group).map(|_| ()));
            }
            Action::AddRepo { path, group } => {
                // Run `git::discover` on the status worker pool rather than blocking the single
                // SQLite registry thread on filesystem/git subprocess I/O.
                let store = self.runtime.store_handle();
                self.runtime
                    .status
                    .execute(move || match git::discover(&path) {
                        Ok(root) => store.run(move |db| {
                            db.register(&root, group).map_err(|e| e.to_string())?;
                            Ok(Event::Board {
                                board: db.board().map_err(|e| e.to_string())?,
                                reload: false,
                                notice: None,
                            })
                        }),
                        Err(err) => store.run(move |_| Err(err)),
                    });
            }
            Action::AddRepos { paths, group } => {
                if paths.is_empty() {
                    return;
                }
                let scan_pool = self.runtime.scan.clone();
                let store = self.runtime.store_handle();
                self.runtime.status.execute(move || {
                    let mut roots = BTreeSet::new();
                    let mut non_git_dirs = Vec::new();
                    let mut skipped = 0usize;
                    let mut first_error = None;
                    for path in paths {
                        let candidate = if path.is_file() {
                            path.parent().map(PathBuf::from).unwrap_or(path)
                        } else {
                            path
                        };
                        match git::discover(&candidate) {
                            Ok(root) => {
                                roots.insert(root);
                            }
                            Err(err) => {
                                if candidate.is_dir() {
                                    non_git_dirs.push(candidate);
                                }
                                skipped += 1;
                                if first_error.is_none() {
                                    first_error = Some(err);
                                }
                            }
                        }
                    }
                    if roots.is_empty() {
                        if let Some(container) = non_git_dirs.into_iter().next() {
                            let container_scan = container.clone();
                            scan_pool.run(move || {
                                let outcome = crate::nested::scan_nested_repos(
                                    &container_scan,
                                    DEFAULT_MAX_DEPTH,
                                    DEFAULT_MAX_DIRS,
                                );
                                Event::ContainerScan {
                                    container: container_scan,
                                    group,
                                    outcome,
                                }
                            });
                            store.run(move |db| {
                                Ok(Event::Board {
                                    board: db.board().map_err(|e| e.to_string())?,
                                    reload: false,
                                    notice: Some(
                                        crate::i18n::tr(
                                            "正在扫描文件夹内的 Git 仓库…",
                                            "Scanning folder for Git repositories…",
                                        )
                                        .to_owned(),
                                    ),
                                })
                            });
                            return;
                        }
                        let err_msg = first_error.unwrap_or_else(|| {
                            crate::i18n::tr(
                                "所选路径不是有效的 Git 仓库目录",
                                "Dropped path is not a valid Git repository",
                            )
                            .to_owned()
                        });
                        store.run(move |_| Err(err_msg));
                        return;
                    }
                    let roots_vec: Vec<PathBuf> = roots.into_iter().collect();
                    let root_count = roots_vec.len();
                    store.run(move |db| {
                        db.register_batch(&roots_vec, group)
                            .map_err(|e| e.to_string())?;
                        let _ = db.set_group_expanded(group, true);
                        let notice = (skipped > 0).then(|| {
                            if crate::i18n::is_zh() {
                                format!(
                                    "已添加 {root_count} 个仓库，跳过 {skipped} 个非 Git 目录"
                                )
                            } else {
                                format!(
                                    "Added {root_count} repositories; skipped {skipped} non-Git item(s)"
                                )
                            }
                        });
                        Ok(Event::Board {
                            board: db.board().map_err(|e| e.to_string())?,
                            reload: false,
                            notice,
                        })
                    });
                });
            }
            Action::RepairRepo { id, .. } | Action::RemoveRepo(id) if self.writing(id) => {
                self.message = Some(
                    crate::i18n::tr(
                        "此工作树正在执行 Git 操作，完成后可修改登记",
                        "This repository is running a Git operation; try again once finished",
                    )
                    .into(),
                );
            }
            Action::RepairRepo { id, path } => {
                let store = self.runtime.store_handle();
                self.runtime
                    .status
                    .execute(move || match git::discover(&path) {
                        Ok(root) => store.run(move |db| {
                            db.repair_path(id, &root).map_err(|e| e.to_string())?;
                            Ok(Event::Board {
                                board: db.board().map_err(|e| e.to_string())?,
                                reload: false,
                                notice: None,
                            })
                        }),
                        Err(err) => store.run(move |_| Err(err)),
                    });
            }
            Action::RemoveRepo(id) => self.edit_catalog(move |db| db.unregister(id)),
            Action::RemoveRepoWithNested { id, remove_nested } => {
                let (_, affected) = self.removal_impact_for_repo(id, remove_nested);
                if affected.iter().any(|repo_id| self.writing(*repo_id)) {
                    self.message = Some(
                        crate::i18n::tr(
                            "此工作树或其子仓库正在执行 Git 操作，完成后可修改登记",
                            "This repository or one of its nested repositories is running a Git operation",
                        )
                        .to_owned(),
                    );
                    return;
                }
                self.edit_catalog(move |db| {
                    db.unregister_with_nested(id, remove_nested).map(|_| ())
                });
            }
            Action::AddMember { id, group } => {
                self.edit_catalog(move |db| db.add_member(id, group))
            }
            Action::RemoveMember { id, group } => {
                self.edit_catalog(move |db| db.remove_member(id, group))
            }
            Action::MoveMember { id, from, to } => {
                self.edit_catalog(move |db| db.move_member(id, from, to))
            }
            Action::SelectCommit(oid) => self.select_commit(&oid),
            Action::SelectCommits {
                oids,
                primary,
                anchor,
            } => self.select_commits(&oids, primary.as_deref(), anchor.as_deref()),
            Action::SetBranchFilter(filter) => {
                if self.branch_filter != filter {
                    self.branch_filter = filter;
                    self.history_limit = crate::history::RECENT_LIMIT;
                    self.load_history();
                }
            }
            Action::SetShowChangesToParents(show) => self.set_show_changes_to_parents(show),
            Action::LoadMoreHistory => {
                self.history_limit = self
                    .history_limit
                    .saturating_add(crate::history::RECENT_LIMIT);
                self.load_history();
            }
            Action::SelectFile(path) => self.select_file(&path),
            Action::SelectParentFile { parent_oid, path } => {
                self.select_parent_file(&parent_oid, &path);
            }
            Action::CloseDiff => self.close_diff(),
            Action::SetDiffFullContext(full) => {
                if self.diff_full_context != full {
                    self.diff_full_context = full;
                    if let Some(path) = self.selected_file.clone() {
                        if let Some(parent_oid) = self.selected_file_parent.clone() {
                            self.select_parent_file(&parent_oid, &path);
                        } else {
                            self.select_file(&path);
                        }
                    }
                }
            }
            Action::SetDiffIgnoreWhitespace(ignore) => {
                let changed = self.diff_ignore_whitespace != ignore
                    || self.daily.diff_ignore_whitespace != ignore
                    || self.stashes.diff_ignore_whitespace != ignore;
                self.diff_ignore_whitespace = ignore;
                self.daily.diff_ignore_whitespace = ignore;
                self.stashes.diff_ignore_whitespace = ignore;
                if changed {
                    if let Some(path) = self.selected_file.clone() {
                        if let Some(parent_oid) = self.selected_file_parent.clone() {
                            self.select_parent_file(&parent_oid, &path);
                        } else {
                            self.select_file(&path);
                        }
                    }
                    if self.panel == Panel::Commit {
                        if let (Some(snapshot), Some((side, path))) =
                            (self.daily.changes.clone(), self.daily.selection.clone())
                        {
                            self.open_change(snapshot, side, path);
                        }
                    } else {
                        self.daily.diff = None;
                    }
                    if self.panel == Panel::Stash {
                        if let (Some(entry), Some(file)) = (
                            self.stashes.selected.clone(),
                            self.stashes.selected_file.clone(),
                        ) {
                            self.open_stash_file(entry, file);
                        }
                    } else {
                        self.stashes.diff = None;
                    }
                }
            }
            Action::ToggleDir(path) => self.toggle_dir(&path),
            Action::ExpandProjectDir(path) => self.expand_project_dir(&path),
            Action::ReloadProjectTree => self.reload_tree(),
            Action::CollapseAllProjectDirs => self.collapse_all_dirs(),
            Action::OpenProjectFile(path) => self.open_project_file(path, false),
            Action::ReloadProjectFile(path) => self.open_project_file(path, true),
            Action::LoadProjectFileBlame(path) => self.load_project_file_blame(path),
            Action::ActivateProjectFile(path) => self.activate_project_file(path),
            Action::CloseProjectFile(path) => self.close_project_file(&path),
            Action::SaveProjectFile { path, content } => self.save_project_file(path, content),
            Action::CreateProjectFile(path) => self.create_project_file(path),
            Action::CreateProjectDir(path) => self.create_project_dir(path),
            Action::RenameProjectEntry { from, to } => self.rename_project_entry(from, to),
            Action::DeleteProjectEntry(path) => self.delete_project_entry(path),
            Action::ToggleNested(parent) => {
                let mut next_expanded = None;
                let mut children_to_refresh = Vec::new();
                if let Some(entry) = self.nested.get_mut(&parent) {
                    entry.expanded = !entry.expanded;
                    next_expanded = Some(entry.expanded);
                    if entry.expanded {
                        children_to_refresh = entry.children.clone();
                    }
                }
                if let Some(expanded) = next_expanded {
                    self.bump_board_version();
                    self.runtime.store(move |db| {
                        db.set_nested_expanded(parent, expanded)
                            .map_err(|e| e.to_string())?;
                        Ok(Event::Noop)
                    });
                    for child in children_to_refresh {
                        if self.repo(child).is_some_and(|r| r.stale || !r.has_status()) {
                            self.start_status_if_changed(child);
                        }
                        if Some(child) != self.selected
                            && self
                                .repo(child)
                                .is_some_and(|r| r.dirty_stale || r.local_changes.is_none())
                        {
                            self.start_dirty_check(child);
                        }
                    }
                } else {
                    self.edit_catalog(move |db| db.toggle_nested_expanded(parent));
                }
            }
            Action::ScanNested(parent) => {
                if let Some(target) = self.repo(parent).map(|r| r.target.clone()) {
                    self.dismissed_nested.remove(&parent);
                    self.discovered_nested.remove(&parent);
                    self.scanning_nested.insert(parent);
                    self.bump_board_version();
                    self.edit_catalog(move |db| db.clear_dismissed_nested(parent));
                    self.start_nested_scan(target, true);
                }
            }
            Action::AdoptNested {
                parent,
                paths,
                mode,
            } => {
                if paths.is_empty() {
                    return;
                }
                self.discovered_nested.remove(&parent);
                self.bump_board_version();
                let store = self.runtime.store_handle();
                self.runtime.status.execute(move || {
                    let roots = discover_unique_roots(paths);
                    if roots.is_empty() {
                        store.run(|_| {
                            Err(crate::i18n::tr(
                                "没有可纳管的有效 Git 仓库",
                                "No valid Git repositories to adopt",
                            )
                            .to_owned())
                        });
                        return;
                    }
                    store.run(move |db| {
                        match mode {
                            NestedAdoptMode::UnderParent => {
                                db.attach_nested_repos(parent, &roots)
                                    .map_err(|e| e.to_string())?;
                            }
                            NestedAdoptMode::NewGroup(name) => {
                                let group_id = db.create_group(&name).map_err(|e| e.to_string())?;
                                db.register_batch(&roots, Some(group_id))
                                    .map_err(|e| e.to_string())?;
                                let _ = db.set_group_expanded(Some(group_id), true);
                                // Remember these paths as handled for the parent so the banner won't re-appear.
                                let _ = db.dismiss_nested_paths(parent, &roots);
                            }
                        }
                        Ok(Event::Board {
                            board: db.board().map_err(|e| e.to_string())?,
                            reload: false,
                            notice: None,
                        })
                    });
                });
            }
            Action::DismissNested { parent, paths } => {
                self.discovered_nested.remove(&parent);
                self.bump_board_version();
                if !paths.is_empty() {
                    self.edit_catalog(move |db| db.dismiss_nested_paths(parent, &paths));
                }
            }
            Action::DetachNested { parent, child } => {
                self.edit_catalog(move |db| db.detach_nested_repo(parent, child));
            }
            Action::RefreshWithNested(parent) => {
                let label = self
                    .repo(parent)
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| crate::i18n::tr("子仓库", "Sub-repos").to_owned());
                let mut ids = vec![parent];
                if let Some(nested) = self.nested.get(&parent) {
                    ids.extend(nested.children.iter().copied());
                }
                self.start_batch_fetch(label, ids);
            }
            Action::ImportContainerRepos {
                paths,
                new_group_name,
                group,
            } => {
                self.container_discovery = None;
                if paths.is_empty() {
                    return;
                }
                let store = self.runtime.store_handle();
                self.runtime.status.execute(move || {
                    let roots = discover_unique_roots(paths);
                    if roots.is_empty() {
                        store.run(|_| {
                            Err(crate::i18n::tr(
                                "没有可导入的有效 Git 仓库",
                                "No valid Git repositories to import",
                            )
                            .to_owned())
                        });
                        return;
                    }
                    store.run(move |db| {
                        let target_group = if let Some(name) = new_group_name {
                            Some(db.create_group(&name).map_err(|e| e.to_string())?)
                        } else {
                            group
                        };
                        db.register_batch(&roots, target_group)
                            .map_err(|e| e.to_string())?;
                        let _ = db.set_group_expanded(target_group, true);
                        Ok(Event::Board {
                            board: db.board().map_err(|e| e.to_string())?,
                            reload: false,
                            notice: None,
                        })
                    });
                });
            }
            Action::ClearContainerDiscovery => {
                self.container_discovery = None;
            }
            Action::ScanUnscannedDirty => {
                let ids: Vec<WorktreeId> = self
                    .repos
                    .iter()
                    .filter(|r| Some(r.target.id) != self.selected && r.is_dirty_unscanned())
                    .map(|r| r.target.id)
                    .collect();
                self.enqueue_background_dirty(ids, true);
            }
            Action::ClearMessage => self.clear_daily_message(),
        }
    }

    pub fn apply(&mut self, update: Update) {
        match update.0 {
            Event::Daily(event) => self.apply_daily(*event),
            Event::Stash(event) => self.apply_stash(*event),
            Event::CherryPick(event) => self.apply_cherry_pick(*event),
            Event::RepoOp(event) => self.apply_repo_op(*event),
            Event::Shelf(event) => self.apply_shelf(*event),
            Event::Board {
                board,
                reload,
                notice,
            } => {
                self.apply_board(board, reload);
                if notice.is_some() {
                    self.message = notice;
                }
            }
            Event::Error(message) => {
                self.ready = true;
                self.message = Some(message);
            }
            Event::Status {
                snapshot,
                common,
                stamp,
                linked_worktree_count,
            } => self.apply_status(snapshot, common, stamp, linked_worktree_count),
            Event::ActiveLinkedStatus {
                request,
                target,
                snapshot,
            } => self.apply_active_linked_status(request, target, snapshot),
            Event::StatusUnchanged { target } => self.apply_status_unchanged(target),
            Event::DirtyCount { target, result } => self.apply_dirty_count(target, result),
            Event::Noop => {}
            Event::Fetched {
                before,
                common,
                result,
                at,
                silent,
            } => self.apply_fetch(before, common, result, at, silent),
            Event::FetchedAll {
                before,
                common,
                result,
                at,
                silent,
            } => self.apply_fetch_all(before, common, result, at, silent),
            Event::FetchCancelled { target } => self.apply_fetch_cancelled(target),
            Event::FetchTime {
                target,
                config,
                tracking,
                at,
                comparison,
            } => self.apply_time(target, config, tracking, at, comparison),
            Event::History(tag, data) if tag == self.history_request => self.apply_history(data),
            Event::Changes(tag, data) if tag == self.changes_request => self.apply_changes(data),
            Event::CommitRefs(tag, data) if tag == self.commit_refs_request => {
                self.apply_commit_refs(data)
            }
            Event::Patch(tag, data) if tag == self.patch_request => {
                self.diff_loading = false;
                self.diff = Some(data.unwrap_or_else(|e| {
                    if crate::i18n::is_zh() {
                        format!("读取 Diff 失败（{e}）")
                    } else {
                        format!("Could not read the diff ({e})")
                    }
                }));
            }
            Event::Directory(tag, path, data) if self.dir_requests.get(&path) == Some(&tag) => {
                self.apply_directory(path, data)
            }
            Event::ProjectGitStatus(tag, map) if tag == self.project_status_request => {
                self.project_git_status = map;
            }
            Event::ProjectFileLoaded {
                request,
                path,
                result,
                gutter,
            } if self.project_file_requests.get(&path) == Some(&request) => {
                self.apply_project_file_loaded(path, result, gutter);
            }
            Event::ProjectFileBlameLoaded {
                request,
                path,
                result,
            } if self.project_blame_requests.get(&path) == Some(&request) => {
                self.apply_project_file_blame_loaded(path, result);
            }
            Event::ProjectFileGutterLoaded {
                request,
                path,
                gutter,
            } if self.project_gutter_requests.get(&path) == Some(&request) => {
                self.project_gutter_requests.remove(&path);
                if let Some(entry) = self.open_project_files.iter_mut().find(|f| f.path == path) {
                    entry.gutter_diff = gutter;
                }
            }
            Event::ProjectFileMutated { target, result } => {
                self.apply_project_file_mutated(target, result);
            }
            Event::NestedScan {
                target,
                outcome,
                manual,
            } => self.apply_nested_scan(target, outcome, manual),
            Event::ContainerScan {
                container,
                group,
                outcome,
            } => self.apply_container_scan(container, group, outcome),
            _ => {} // The selected worktree, commit, file or directory changed in the meantime.
        }
    }

    fn apply_board(&mut self, board: RegistryBoard, reload: bool) {
        self.ready = true;
        let previous = self.owner_target();
        let mut old: BTreeMap<_, _> = std::mem::take(&mut self.repos)
            .into_iter()
            .map(|r| (r.target.id, r))
            .collect();
        let mut reads = Vec::new();
        self.repos = board
            .worktrees
            .into_iter()
            .map(|target| {
                if let Some(row) = old.remove(&target.id).filter(|r| r.target == target) {
                    if reload {
                        reads.push(target.id);
                    }
                    row
                } else {
                    reads.push(target.id);
                    RepoRow::new(target)
                }
            })
            .collect();
        self.writes.retain(|id, record| {
            self.repos
                .binary_search_by_key(id, |r| r.target.id)
                .ok()
                .is_some_and(|i| {
                    self.repos[i].target == record.target
                        || self.active_linked.as_ref().is_some_and(|linked| {
                            linked.owner_id == *id && linked.target == record.target
                        })
                })
        });
        if let Some(tracker) = &mut self.batch_fetch {
            tracker
                .pending
                .retain(|id| self.repos.binary_search_by_key(id, |r| r.target.id).is_ok());
            if tracker.pending.is_empty() {
                self.batch_fetch = None;
            }
        }
        let mut assigned = BTreeSet::new();
        self.groups = board
            .groups
            .into_iter()
            .map(|g| {
                assigned.extend(g.members.iter().copied());
                GroupView {
                    id: Some(g.id),
                    name: g.name,
                    expanded: g.expanded,
                    members: g.members,
                }
            })
            .collect();
        let mut nested_children = BTreeSet::new();
        self.nested = board
            .nested
            .into_iter()
            .map(|(parent, entry)| {
                nested_children.extend(entry.children.iter().copied());
                (
                    parent,
                    NestedChildrenView {
                        expanded: entry.expanded,
                        children: entry.children,
                    },
                )
            })
            .collect();
        self.dismissed_nested = board
            .dismissed_nested
            .into_iter()
            .map(|(parent, paths)| (parent, paths.into_iter().collect()))
            .collect();

        // Filter out already-attached or dismissed paths from pending discovery banners.
        let valid_ids: BTreeSet<WorktreeId> = self.repos.iter().map(|r| r.target.id).collect();
        self.auto_fetch_records
            .retain(|id, _| valid_ids.contains(id));
        self.auto_fetch_queue
            .retain(|job| valid_ids.contains(&job.id));
        self.auto_fetch_queued.retain(|id| valid_ids.contains(id));
        self.auto_fetch_in_flight
            .retain(|id, _| valid_ids.contains(id));
        self.discovered_nested
            .retain(|parent, _| valid_ids.contains(parent));
        self.scanning_nested
            .retain(|parent| valid_ids.contains(parent));
        let repo_roots: BTreeMap<WorktreeId, PathBuf> = self
            .repos
            .iter()
            .map(|r| (r.target.id, r.target.root.clone()))
            .collect();
        let parent_keys: Vec<_> = self.discovered_nested.keys().copied().collect();
        for parent in parent_keys {
            let attached_roots: BTreeSet<&PathBuf> = self
                .nested
                .get(&parent)
                .into_iter()
                .flat_map(|n| n.children.iter())
                .filter_map(|child| repo_roots.get(child))
                .collect();
            let dismissed = self.dismissed_nested.get(&parent);
            if let Some(items) = self.discovered_nested.get_mut(&parent) {
                items.retain(|item| {
                    !attached_roots.contains(&item.root)
                        && !dismissed.is_some_and(|set| set.contains(&item.root))
                });
                if items.is_empty() {
                    self.discovered_nested.remove(&parent);
                }
            }
        }

        let members: Vec<_> = self
            .repos
            .iter()
            .map(|r| r.target.id)
            .filter(|id| !assigned.contains(id) && !nested_children.contains(id))
            .collect();
        if !members.is_empty() {
            self.groups.push(GroupView {
                id: None,
                name: crate::i18n::tr("未分组", "Ungrouped").into(),
                expanded: board.ungrouped_expanded,
                members,
            });
        }
        let id = self
            .selected
            .filter(|id| self.repo(*id).is_some())
            .or_else(|| self.repos.first().map(|r| r.target.id));
        let target_changed = previous != id.and_then(|id| self.repo(id)).map(|r| r.target.clone());
        if target_changed {
            self.active_linked = None;
        }
        self.select(id, target_changed);
        if reload && !target_changed {
            self.load_history();
            self.load_branches();
            self.load_cherry_pick_state();
            self.load_repo_op_states();
            if self.panel == Panel::ProjectFiles {
                self.refresh_tree_silently();
            }
            self.load_working_changes();
            self.load_stashes();
            self.load_shelves();
            self.load_worktrees(self.panel == Panel::Worktrees);
            if self.active_linked.is_some() {
                self.load_active_linked_status();
            }
        }
        let visible = self.visible_worktree_ids();
        let selected = self.selected;
        reads.sort_by_key(|&id| {
            if Some(id) == selected {
                0u8
            } else if visible.contains(&id) {
                1u8
            } else {
                2u8
            }
        });
        for id in &reads {
            self.start_status(*id);
        }
        {
            let repos = &self.repos;
            let has_repo =
                |id: &WorktreeId| repos.binary_search_by_key(id, |r| r.target.id).is_ok();
            self.background_dirty_queue.retain(has_repo);
            self.background_dirty_queued.retain(has_repo);
            self.background_dirty_in_flight.retain(|id| {
                repos
                    .binary_search_by_key(id, |r| r.target.id)
                    .ok()
                    .is_some_and(|idx| repos[idx].is_dirty_loading())
            });
        }
        // 低并发独立后台池先立即扫描展开可见仓库，折叠组/折叠子仓进入 2 并发节流滑窗自动后台补扫，
        // 既避免冷启动风暴又让所有仓库的改动数最终自动准确；当前选中仓由 `load_working_changes` 喂数。
        let mut background_reads = Vec::new();
        for id in reads {
            if Some(id) == selected {
                continue;
            }
            if visible.contains(&id) {
                self.start_dirty_check(id);
            } else if let Some(row) = self.repo_mut(id) {
                row.dirty_stale = true;
                background_reads.push(id);
            }
        }
        self.enqueue_background_dirty(background_reads, false);
        self.bump_board_version();
        // Trigger low-priority async nested scan once per visible top-level worktree revision so
        // collapsed groups never saturate the scan pool ahead of interactive drops or scans.
        let targets_to_scan: Vec<WorktreeTarget> = self
            .repos
            .iter()
            .filter(|r| !nested_children.contains(&r.target.id) && visible.contains(&r.target.id))
            .filter(|r| {
                self.scanned_nested
                    .insert((r.target.id, r.target.path_revision))
            })
            .map(|r| r.target.clone())
            .collect();
        for target in targets_to_scan {
            self.start_nested_scan(target, false);
        }
    }

    fn start_nested_scan(&self, target: WorktreeTarget, manual: bool) {
        let root = target.root.clone();
        if manual {
            self.runtime.scan.run(move || {
                let outcome =
                    crate::nested::scan_nested_repos(&root, DEFAULT_MAX_DEPTH, DEFAULT_MAX_DIRS);
                Event::NestedScan {
                    target,
                    outcome,
                    manual: true,
                }
            });
        } else {
            let events = self.runtime.events_sender();
            self.runtime.scan.execute(move || {
                let outcome =
                    crate::nested::scan_nested_repos(&root, DEFAULT_MAX_DEPTH, DEFAULT_MAX_DIRS);
                if !outcome.repos.is_empty() {
                    let _ = events.send_blocking(Update(Event::NestedScan {
                        target,
                        outcome,
                        manual: false,
                    }));
                }
            });
        }
    }

    fn apply_nested_scan(
        &mut self,
        target: WorktreeTarget,
        outcome: NestedScanOutcome,
        manual: bool,
    ) {
        self.scanning_nested.remove(&target.id);
        let Some(current) = self.repo(target.id) else {
            return;
        };
        if current.target != target {
            return;
        }
        let attached_roots: BTreeSet<PathBuf> = self
            .nested
            .get(&target.id)
            .into_iter()
            .flat_map(|n| n.children.iter())
            .filter_map(|child| self.repo(*child).map(|r| r.target.root.clone()))
            .collect();
        let dismissed = self.dismissed_nested.get(&target.id);
        let fresh: Vec<DiscoveredNestedRepo> = outcome
            .repos
            .into_iter()
            .filter(|item| {
                !attached_roots.contains(&item.root)
                    && !dismissed.is_some_and(|set| set.contains(&item.root))
            })
            .collect();
        if fresh.is_empty() {
            self.discovered_nested.remove(&target.id);
            if manual {
                self.message = Some(
                    crate::i18n::tr(
                        "未在子目录中发现新的 Git 仓库",
                        "No new nested Git repositories found",
                    )
                    .to_owned(),
                );
            }
        } else {
            self.discovered_nested.insert(target.id, fresh);
        }
        self.bump_board_version();
    }

    fn apply_container_scan(
        &mut self,
        container: PathBuf,
        group: Option<GroupId>,
        outcome: NestedScanOutcome,
    ) {
        if outcome.repos.is_empty() {
            self.message = Some(
                crate::i18n::tr(
                    "所选文件夹及其子目录中未找到 Git 仓库",
                    "No Git repositories found in the dropped folder",
                )
                .to_owned(),
            );
            return;
        }
        self.message = None;
        let folder_name = container
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Repositories".to_owned());
        self.container_discovery = Some(ContainerDiscovery {
            container,
            folder_name,
            group,
            repos: outcome.repos,
            truncated: outcome.truncated,
        });
    }
}

/// Resolves and deduplicates repository roots, parallelizing across worker threads when importing
/// large batches so discovery never blocks the single-threaded SQLite registry worker.
fn discover_unique_roots(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    if paths.len() <= 8 {
        let mut roots = Vec::with_capacity(paths.len());
        let mut seen = BTreeSet::new();
        for path in paths {
            if let Ok(root) = git::discover(&path)
                && seen.insert(root.clone())
            {
                roots.push(root);
            }
        }
        return roots;
    }

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(2, 6)
        .min(paths.len());
    let chunk_size = paths.len().div_ceil(workers);
    let per_chunk: Vec<Vec<PathBuf>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in paths.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                chunk
                    .iter()
                    .filter_map(|path| git::discover(path).ok())
                    .collect::<Vec<_>>()
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut roots = Vec::with_capacity(paths.len());
    let mut seen = BTreeSet::new();
    for chunk in per_chunk {
        for root in chunk {
            if seen.insert(root.clone()) {
                roots.push(root);
            }
        }
    }
    roots
}
