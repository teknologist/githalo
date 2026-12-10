//! Resolve configured targets and run the confirmed single-ref operation.

use crate::wsl::GitCommandExt as _;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{HEADS, WorktreeState, exact_ref_oid, operation_failure, optional_os, stale};
use crate::git::{
    FetchOutcome, checked, commit_oid, config_values, failure, is_oid, line_content, os_string,
    read_command, ref_exists, refspec_match, run, split_at_byte,
};
use crate::i18n::{is_zh, tr};
use crate::worktree::{UpstreamConfig, WorktreeTarget};

mod recovery;
use recovery::fast_forward;

/// Throttled real-time progress snapshot emitted while a remote Pull or Push is running.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteProgress {
    pub percent: Option<u8>,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteOperation {
    Pull,
    Push,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PullStrategy {
    #[default]
    FastForwardOnly,
    Merge,
    Rebase,
}

impl PullStrategy {
    pub fn label(self) -> &'static str {
        match self {
            Self::FastForwardOnly => crate::i18n::tr(
                tr("仅快进（--ff-only）", "Fast-forward only (--ff-only)"),
                "Fast-forward (--ff-only)",
            ),
            Self::Merge => crate::i18n::tr(tr("合并（Merge）", "Merge"), "Merge"),
            Self::Rebase => crate::i18n::tr(tr("变基（Rebase）", "Rebase"), "Rebase"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::FastForwardOnly => crate::i18n::tr(
                tr(
                    "仅当本地没有分叉提交时快进更新，最安全且不产生额外提交",
                    "Fast-forwards only when there are no diverging local commits. Safest, and creates no extra commit.",
                ),
                "Update only when the branch can fast-forward cleanly without extra commits",
            ),
            Self::Merge => crate::i18n::tr(
                tr(
                    "分叉时创建合并提交整合上游改动，遇冲突进入合并解决流程",
                    "Creates a merge commit when branches diverge, and goes to conflict resolution if needed.",
                ),
                "Create a merge commit when diverged; conflicts open the merge resolver",
            ),
            Self::Rebase => crate::i18n::tr(
                tr(
                    "将本地提交重放到上游最新提交之上（自动启用 --autostash），保持线性历史",
                    "Replays local commits on top of the latest upstream commit (--autostash is enabled automatically) to keep history linear.",
                ),
                "Replay local commits onto upstream with --autostash to keep history linear",
            ),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PushOptions {
    pub force_with_lease: bool,
    pub up_to_oid: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemotePreview {
    kind: RemoteOperation,
    state: WorktreeState,
    branch_ref: OsString,
    branch_oid: String,
    is_current_branch: bool,
    known_diverged: bool,
    remote: OsString,
    remote_ref: OsString,
    endpoint: Option<RemoteEndpoint>,
    tracking_ref: Option<OsString>,
    /// 预览期固化的本地跟踪引用 OID，供 Push `--force-with-lease` 防后台 Fetch 竞态绕过。
    expected_tracking_oid: Option<String>,
    outgoing: Option<Vec<(String, String)>>,
}

impl RemotePreview {
    /// Up to seven local commits compared with the actual push target's tracking ref.
    pub fn outgoing(&self) -> Option<&[(String, String)]> {
        self.outgoing.as_deref()
    }

    pub fn kind(&self) -> RemoteOperation {
        self.kind
    }

    pub fn worktree(&self) -> &WorktreeTarget {
        &self.state.target
    }

    pub fn branch_ref(&self) -> &OsStr {
        &self.branch_ref
    }

    pub fn head_oid(&self) -> &str {
        &self.branch_oid
    }

    pub fn is_current_branch(&self) -> bool {
        self.is_current_branch
    }

    pub fn is_known_diverged(&self) -> bool {
        self.known_diverged
    }

    /// `.` is Git's name for an upstream in the same local repository.
    pub fn remote(&self) -> &OsStr {
        &self.remote
    }

    pub fn remote_ref(&self) -> &OsStr {
        &self.remote_ref
    }

    /// The effective URL with authority credentials and query removed.
    pub fn remote_url(&self) -> Option<&OsStr> {
        self.endpoint
            .as_ref()
            .map(|endpoint| endpoint.display.as_os_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteOutcome {
    Pulled {
        head_oid: String,
        fetched: Option<FetchOutcome>,
    },
    PulledWithConflict {
        strategy: PullStrategy,
        fetched: Option<FetchOutcome>,
    },
    Pushed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteFailure {
    pub message: String,
    /// Pull may have already updated the upstream tracking ref before its fast-forward failed.
    pub fetched: Option<FetchOutcome>,
}

impl std::fmt::Display for RemoteFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RemoteFailure {}

impl From<String> for Box<RemoteFailure> {
    fn from(message: String) -> Self {
        Box::new(RemoteFailure {
            message,
            fetched: None,
        })
    }
}

#[derive(Clone, Eq, PartialEq)]
struct RemoteEndpoint {
    url: OsString,
    display: OsString,
    pack: Option<OsString>,
}

impl std::fmt::Debug for RemoteEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("RemoteEndpoint")
            .field(&self.display)
            .finish()
    }
}

pub fn preview_pull(target: &WorktreeTarget) -> Result<RemotePreview, String> {
    preview_pull_for_branch(target, None)
}

pub fn preview_pull_branch(
    target: &WorktreeTarget,
    branch_ref: &OsStr,
) -> Result<RemotePreview, String> {
    preview_pull_for_branch(target, Some(branch_ref))
}

fn preview_pull_for_branch(
    target: &WorktreeTarget,
    requested_branch: Option<&OsStr>,
) -> Result<RemotePreview, String> {
    let state = WorktreeState::read(target)?;
    let (branch_ref, branch_oid, is_current_branch) =
        resolve_target_branch(&state, requested_branch, true)?;
    let root = &target.root;
    let name = branch_name(&branch_ref)?;
    let non_current_label = (!is_current_branch).then(|| name.to_string_lossy().into_owned());
    let merge_refs = config_values(root, &branch_key(&name, ".merge"))?;
    let remote_ref = upstream_ref(&merge_refs, non_current_label.as_deref())?.to_os_string();
    check_ref(root, &remote_ref)?;
    let remote = fetch_remote(root, &name)?;
    let (endpoint, tracking_ref, upstream_oid) = if remote == "." {
        let oid = exact_ref_oid(&state, &remote_ref)?;
        (None, None, Some(oid))
    } else {
        let endpoint = remote_endpoint(&state, &remote, RemoteOperation::Pull)?;
        let tracking_ref = tracking_ref(&state, &remote, &remote_ref, RemoteOperation::Pull)?;
        let upstream_oid = tracking_ref
            .as_deref()
            .map(|reference| optional_tracking_oid(&state, reference))
            .transpose()?
            .flatten();
        (Some(endpoint), tracking_ref, upstream_oid)
    };
    let known_diverged = if !is_current_branch
        && let Some(upstream_oid) = upstream_oid.as_deref()
        && upstream_oid != branch_oid
    {
        !is_ancestor(&state, &branch_oid, upstream_oid)?
            && !is_ancestor(&state, upstream_oid, &branch_oid)?
    } else {
        false
    };
    Ok(RemotePreview {
        kind: RemoteOperation::Pull,
        state,
        branch_ref,
        branch_oid,
        is_current_branch,
        known_diverged,
        remote,
        remote_ref,
        endpoint,
        tracking_ref,
        expected_tracking_oid: None,
        outgoing: None,
    })
}

pub fn preview_push(target: &WorktreeTarget) -> Result<RemotePreview, String> {
    preview_push_for_branch(target, None)
}

pub fn preview_push_branch(
    target: &WorktreeTarget,
    branch_ref: &OsStr,
) -> Result<RemotePreview, String> {
    preview_push_for_branch(target, Some(branch_ref))
}

fn preview_push_for_branch(
    target: &WorktreeTarget,
    requested_branch: Option<&OsStr>,
) -> Result<RemotePreview, String> {
    let state = WorktreeState::read(target)?;
    let (branch_ref, branch_oid, is_current_branch) =
        resolve_target_branch(&state, requested_branch, false)?;
    let root = &target.root;
    let name = branch_name(&branch_ref)?;
    let non_current_label = (!is_current_branch).then(|| name.to_string_lossy().into_owned());
    let fetch_remote = fetch_remote(root, &name)?;
    let remote = preferred_config(root, &branch_key(&name, ".pushremote"))?
        .or(preferred_config(root, OsStr::new("remote.pushdefault"))?)
        .unwrap_or_else(|| fetch_remote.clone());
    if remote == "." {
        return Err(tr(
            "推送目标是同一仓库中的本地分支，请配置推送远端",
            "The push target is a local branch in the same repository. Configure a push remote.",
        )
        .into());
    }
    if config_bool(root, &remote_key(&remote, ".mirror"))? {
        return Err(tr("该远端启用了镜像推送，无法确认单个分支的推送目标", "This remote uses mirror push, so the push target of a single branch cannot be confirmed").into());
    }
    let explicit = config_values(root, &remote_key(&remote, ".push"))?;
    let remote_ref = if explicit.is_empty() {
        default_push_ref(
            root,
            &branch_ref,
            &name,
            remote == fetch_remote,
            non_current_label.as_deref(),
        )?
    } else {
        configured_push_ref(&branch_ref, &name, &explicit, is_current_branch)?
    };
    if !remote_ref.as_encoded_bytes().starts_with(HEADS) {
        return Err(tr(
            "普通推送的目标需要是远端分支",
            "A normal push target must be a remote branch",
        )
        .into());
    }
    check_ref(root, &remote_ref)?;
    let endpoint = remote_endpoint(&state, &remote, RemoteOperation::Push)?;
    // A named push also updates its local tracking ref. Check it before Git
    // can follow a symbolic ref or write into the local branch/tag namespaces.
    let tracking_ref = tracking_ref(&state, &remote, &remote_ref, RemoteOperation::Push)?;
    let expected_tracking_oid = tracking_ref
        .as_deref()
        .map(|reference| optional_tracking_oid(&state, reference))
        .transpose()?
        .flatten();
    let outgoing = expected_tracking_oid.as_ref().and_then(|base| {
        let range = format!("{base}..{branch_oid}");
        let output = checked(
            state.command().args([
                "log",
                "-7",
                "--no-show-signature",
                "--no-notes",
                "--format=%H%x09%s",
                &range,
                "--",
            ]),
            tr("无法读取待推送提交", "Could not read the commits to push"),
        )
        .ok()?;
        Some(
            String::from_utf8_lossy(&output)
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .map(|(oid, subject)| (oid.to_owned(), subject.to_owned()))
                .collect(),
        )
    });
    Ok(RemotePreview {
        kind: RemoteOperation::Push,
        state,
        branch_ref,
        branch_oid,
        is_current_branch,
        known_diverged: false,
        remote,
        remote_ref,
        endpoint: Some(endpoint),
        tracking_ref,
        expected_tracking_oid,
        outgoing,
    })
}

fn resolve_target_branch(
    state: &WorktreeState,
    requested: Option<&OsStr>,
    reject_other_worktree: bool,
) -> Result<(OsString, String, bool), String> {
    let Some(req) = requested else {
        let branch = checked_out_branch(state)?.to_os_string();
        let oid = state.head_oid.clone().ok_or(tr(
            "当前分支尚无提交",
            "The current branch has no commits yet",
        ))?;
        return Ok((branch, oid, true));
    };
    let name = branch_name(req)?;
    direct_ref(state, req)?;
    let oid = exact_ref_oid(state, req)?;
    let is_current = state.branch_ref.as_deref() == Some(req);
    if !is_current
        && reject_other_worktree
        && let Some(path) = checked_out_worktree_for_branch(state, req)?
    {
        let current_root = state
            .target
            .root
            .canonicalize()
            .unwrap_or_else(|_| state.target.root.clone());
        if path != current_root {
            return Err(if is_zh() {
                format!(
                    "分支 {} 已在工作树 {} 中检出，请切入该工作树执行拉取",
                    name.to_string_lossy(),
                    crate::platform::display_path(&path).display()
                )
            } else {
                format!(
                    "Branch {} is checked out in worktree {}. Switch to that worktree to pull.",
                    name.to_string_lossy(),
                    crate::platform::display_path(&path).display()
                )
            });
        }
    }
    Ok((req.to_os_string(), oid, is_current))
}

fn checked_out_worktree_for_branch(
    state: &WorktreeState,
    reference: &OsStr,
) -> Result<Option<PathBuf>, String> {
    let output = checked(
        state
            .command()
            .env("LC_ALL", "C")
            .args([
                "for-each-ref",
                "--count=1",
                "--format=%(worktreepath)%00",
                "--",
            ])
            .arg(reference),
        tr(
            "无法检查分支工作树占用状态",
            "Could not check whether the branch is used by a worktree",
        ),
    )?;
    if output.is_empty() {
        return Ok(None);
    }
    let Some((raw_path, _)) = split_at_byte(&output, 0) else {
        return Ok(None);
    };
    let Some(os_path) = optional_os(raw_path)? else {
        return Ok(None);
    };
    let path = crate::platform::resolve_git_output_path(&state.target.root, &os_path);
    Ok(Some(path.canonicalize().unwrap_or(path)))
}

fn is_ancestor(state: &WorktreeState, ancestor: &str, descendant: &str) -> Result<bool, String> {
    let mut cmd = state.command();
    use_stored_history(&mut cmd);
    let output = run(cmd.args(["merge-base", "--is-ancestor", ancestor, descendant]))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failure(
            tr(
                "无法检查分支提交关系",
                "Could not check the branch commit relationship",
            ),
            &output,
        )),
    }
}

fn checked_out_branch(state: &WorktreeState) -> Result<&OsStr, String> {
    let branch = state.branch_ref.as_deref().ok_or(tr(
        "当前处于分离 HEAD 状态",
        "Currently in detached HEAD state",
    ))?;
    if state.head_oid.is_none() {
        return Err(tr("当前分支尚无提交", "The current branch has no commits yet").into());
    }
    Ok(branch)
}

fn branch_name(reference: &OsStr) -> Result<OsString, String> {
    os_string(
        reference
            .as_encoded_bytes()
            .strip_prefix(HEADS)
            .ok_or(tr("无效的本地分支引用", "Invalid local branch ref"))?,
    )
}

fn branch_key(name: &OsStr, suffix: &str) -> OsString {
    config_key("branch.", name, suffix)
}

fn remote_key(name: &OsStr, suffix: &str) -> OsString {
    config_key("remote.", name, suffix)
}

fn config_key(prefix: &str, name: &OsStr, suffix: &str) -> OsString {
    let mut key = OsString::from(prefix);
    key.push(name);
    key.push(suffix);
    key
}

fn preferred_config(root: &Path, key: &OsStr) -> Result<Option<OsString>, String> {
    Ok(config_values(root, key)?.pop())
}

fn config_bool(root: &Path, key: &OsStr) -> Result<bool, String> {
    let output = run(read_command(root)
        .args(["config", "--bool", "--get", "--"])
        .arg(key))?;
    match output.status.code() {
        Some(0) => Ok(line_content(&output.stdout)? == b"true"),
        Some(1) if output.stderr.is_empty() => Ok(false),
        _ => Err(failure(
            tr("无法读取 Git 配置", "Could not read Git config"),
            &output,
        )),
    }
}

fn fetch_remote(root: &Path, name: &OsStr) -> Result<OsString, String> {
    if let Some(remote) = preferred_config(root, &branch_key(name, ".remote"))? {
        return Ok(remote);
    }
    let output = checked(
        read_command(root).arg("remote"),
        tr("无法读取 Git 远端", "Could not read the Git remote"),
    )?;
    if let Ok(remote) = line_content(&output)
        && !remote.contains(&b'\n')
    {
        return os_string(remote);
    }
    Ok("origin".into())
}

fn upstream_ref<'a>(
    references: &'a [OsString],
    non_current_name: Option<&str>,
) -> Result<&'a OsStr, String> {
    match references {
        [] => Err(match non_current_name {
            Some(name) => {
                if is_zh() {
                    format!("分支 {name} 未设置上游")
                } else {
                    format!("Branch {name} has no upstream")
                }
            }
            None => tr("当前分支未设置上游", "The current branch has no upstream").into(),
        }),
        [reference] => Ok(reference),
        _ => Err(match non_current_name {
            Some(name) => {
                if is_zh() {
                    format!("分支 {name} 配置了多个上游，请先选择单一上游")
                } else {
                    format!("Branch {name} has multiple upstreams. Choose a single upstream first.")
                }
            }
            None => tr(
                "当前分支配置了多个上游，请先选择单一上游",
                "The current branch has multiple upstreams. Choose a single upstream first.",
            )
            .into(),
        }),
    }
}

fn default_push_ref(
    root: &Path,
    branch: &OsStr,
    name: &OsStr,
    same_remote: bool,
    non_current_name: Option<&str>,
) -> Result<OsString, String> {
    let mode = preferred_config(root, OsStr::new("push.default"))?;
    let mode = mode.as_deref().unwrap_or_else(|| OsStr::new("simple"));
    match mode.as_encoded_bytes() {
        b"current" => Ok(branch.to_os_string()),
        b"simple" if !same_remote => Ok(branch.to_os_string()),
        b"simple" => {
            let merge = config_values(root, &branch_key(name, ".merge"))?;
            if !merge.is_empty() && upstream_ref(&merge, non_current_name)? != branch {
                return Err(tr("本地分支与上游分支名称不同，push.default=simple 无法选择目标", "The local and upstream branch names differ, so push.default=simple cannot pick a target").into());
            }
            Ok(branch.to_os_string())
        }
        b"upstream" | b"tracking" if same_remote => {
            let merge = config_values(root, &branch_key(name, ".merge"))?;
            if merge.is_empty() && config_bool(root, OsStr::new("push.autosetupremote"))? {
                return Ok(branch.to_os_string());
            }
            Ok(upstream_ref(&merge, non_current_name)?.to_os_string())
        }
        b"upstream" | b"tracking" => Err(tr(
            "push.default=upstream 要求推送到上游远端",
            "push.default=upstream requires pushing to the upstream remote",
        )
        .into()),
        b"matching" => Err(tr(
            "push.default=matching 无法确认单个分支的推送目标",
            "push.default=matching cannot confirm the push target of a single branch",
        )
        .into()),
        b"nothing" => Err(tr(
            "push.default=nothing，未配置推送目标",
            "push.default=nothing, no push target configured",
        )
        .into()),
        _ => Err(if is_zh() {
            format!("无法识别 push.default={}", mode.to_string_lossy())
        } else {
            format!("Unrecognized push.default={}", mode.to_string_lossy())
        }),
    }
}

fn configured_push_ref(
    branch: &OsStr,
    short_name: &OsStr,
    rules: &[OsString],
    is_current: bool,
) -> Result<OsString, String> {
    let branch = branch.as_encoded_bytes();
    let short_name = short_name.as_encoded_bytes();
    let mut target = None;
    for rule in rules {
        let rule = rule.as_encoded_bytes();
        if rule.starts_with(b"+") {
            return Err(tr(
                "远端配置了强制推送规则，请检查 remote.*.push",
                "The remote has a forced push rule. Check remote.*.push.",
            )
            .into());
        }
        if let Some(excluded) = rule.strip_prefix(b"^") {
            if (is_current && excluded == b"HEAD")
                || refspec_match(excluded, branch).is_some()
                || refspec_match(excluded, short_name).is_some()
            {
                return Err(tr(
                    "远端的推送规则排除了所选分支",
                    "The remote's push rules exclude the selected branch",
                )
                .into());
            }
            continue;
        }
        let (source, destination) = split_at_byte(rule, b':').unwrap_or((rule, rule));
        if source.is_empty() || destination.is_empty() {
            return Err(tr("远端配置了匹配推送或删除引用规则，无法执行单分支推送", "The remote has a matching-push or delete-ref rule, so a single-branch push cannot run").into());
        }
        let wildcard = source.contains(&b'*');
        let capture = if wildcard {
            refspec_match(source, branch).or_else(|| refspec_match(source, short_name))
        } else {
            ((is_current && source == b"HEAD") || source == branch || source == short_name)
                .then_some(&[][..])
        };
        let Some(capture) = capture else { continue };
        let destination = if rule == b"HEAD" {
            branch.to_vec()
        } else if let Some((prefix, suffix)) = split_at_byte(destination, b'*') {
            [prefix, capture, suffix].concat()
        } else {
            destination.to_vec()
        };
        if destination == b"HEAD" || destination.starts_with(b"^") {
            return Err(tr(
                "配置的推送目标需要是具体的远端分支",
                "The configured push target must be a specific remote branch",
            )
            .into());
        }
        let destination = if destination.starts_with(b"refs/") {
            os_string(&destination)?
        } else {
            os_string(&[HEADS, &destination].concat())?
        };
        if let Some(previous) = &target
            && *previous != destination
        {
            return Err(tr(
                "所选分支配置了多个推送目标",
                "The selected branch has multiple push targets",
            )
            .into());
        }
        target = Some(destination);
    }
    target.ok_or_else(|| {
        tr(
            "远端的推送规则没有包含所选分支",
            "The remote's push rules do not include the selected branch",
        )
        .into()
    })
}

fn remote_endpoint(
    state: &WorktreeState,
    remote: &OsStr,
    kind: RemoteOperation,
) -> Result<RemoteEndpoint, String> {
    let output = if kind == RemoteOperation::Push {
        checked(
            state
                .command()
                .args(["remote", "get-url", "--push", "--all", "--"])
                .arg(remote),
            tr("无法读取推送远端", "Could not read the push remote"),
        )?
    } else {
        checked(
            state
                .command()
                .args(["remote", "get-url", "--"])
                .arg(remote),
            tr("无法读取拉取远端", "Could not read the fetch remote"),
        )?
    };
    let value = line_content(&output)?;
    if value.is_empty() || value.contains(&b'\n') || value.contains(&b'\r') {
        return Err(tr(
            "远端需要一个可明确确认的有效地址",
            "The remote needs a valid URL that can be confirmed",
        )
        .into());
    }
    let pack_key = match kind {
        RemoteOperation::Pull => ".uploadpack",
        RemoteOperation::Push => ".receivepack",
    };
    let pack = config_values(&state.target.root, &remote_key(remote, pack_key))?
        .into_iter()
        .next();
    Ok(RemoteEndpoint {
        url: os_string(value)?,
        display: display_url(value)?,
        pack,
    })
}

fn display_url(url: &[u8]) -> Result<OsString, String> {
    let Some(scheme) = url.windows(3).position(|window| window == b"://") else {
        return os_string(url);
    };
    let (prefix, address) = url.split_at(scheme + 3);
    let authority_end = address
        .iter()
        .position(|byte| matches!(byte, b'/' | b'?' | b'#'))
        .unwrap_or(address.len());
    let (authority, path) = address.split_at(authority_end);
    let host = &authority[authority
        .iter()
        .rposition(|&byte| byte == b'@')
        .map_or(0, |i| i + 1)..];
    let path = path
        .split(|byte| matches!(byte, b'?' | b'#'))
        .next()
        .unwrap_or_default();
    os_string(&[prefix, host, path].concat())
}

fn tracking_ref(
    state: &WorktreeState,
    remote: &OsStr,
    source: &OsStr,
    kind: RemoteOperation,
) -> Result<Option<OsString>, String> {
    let root = &state.target.root;
    let source = source.as_encoded_bytes();
    let rules = config_values(root, &remote_key(remote, ".fetch"))?;
    if kind == RemoteOperation::Pull
        && rules.iter().any(|rule| {
            rule.as_encoded_bytes()
                .strip_prefix(b"^")
                .is_some_and(|pattern| refspec_match(pattern, source).is_some())
        })
    {
        return Err(tr(
            "远端的 Fetch 规则排除了所选引用",
            "The remote's fetch rules exclude the selected ref",
        )
        .into());
    }
    for rule in rules {
        let rule = rule.as_encoded_bytes();
        let rule = rule.strip_prefix(b"+").unwrap_or(rule);
        let Some((from, to)) = split_at_byte(rule, b':') else {
            continue;
        };
        let Some(capture) = refspec_match(from, source) else {
            continue;
        };
        if to.is_empty() {
            continue;
        }
        let name = match split_at_byte(to, b'*') {
            Some((prefix, suffix)) => os_string(&[prefix, capture, suffix].concat())?,
            None => os_string(to)?,
        };
        check_ref(root, &name)?;
        if [
            HEADS,
            b"refs/tags/",
            b"refs/replace/",
            b"refs/bisect/",
            b"refs/rewritten/",
            b"refs/worktree/",
        ]
        .iter()
        .any(|prefix| {
            name.as_encoded_bytes()
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        }) {
            return Err(tr("远端的跟踪引用与本地 Git 引用冲突，无法安全更新", "The remote's tracking ref conflicts with a local Git ref, so it cannot be updated safely").into());
        }
        direct_ref(state, &name)?;
        return Ok(Some(name));
    }
    Ok(None)
}

fn check_ref(root: &Path, reference: &OsStr) -> Result<(), String> {
    if !reference.as_encoded_bytes().starts_with(b"refs/") {
        return Err(tr(
            "操作需要完整的 Git 引用名",
            "The operation needs a full Git ref name",
        )
        .into());
    }
    checked(
        read_command(root).arg("check-ref-format").arg(reference),
        tr("无效的 Git 引用名", "Invalid Git ref name"),
    )
    .map(|_| ())
}

fn direct_ref(state: &WorktreeState, reference: &OsStr) -> Result<(), String> {
    let lookup = run(state
        .command()
        .args(["symbolic-ref", "--quiet", "--no-recurse"])
        .arg(reference))?;
    match lookup.status.code() {
        Some(1) => Ok(()),
        Some(0) => Err(tr(
            "目标跟踪引用是符号引用，无法安全更新",
            "The target tracking ref is a symbolic ref, so it cannot be updated safely",
        )
        .into()),
        _ => Err(failure(
            tr("无法检查跟踪引用", "Could not check the tracking ref"),
            &lookup,
        )),
    }
}

fn optional_tracking_oid(
    state: &WorktreeState,
    reference: &OsStr,
) -> Result<Option<String>, String> {
    direct_ref(state, reference)?;
    if !ref_exists(&state.target.root, reference)? {
        return Ok(None);
    }
    exact_ref_oid(state, reference).map(Some)
}

pub fn run_remote(preview: &RemotePreview) -> Result<RemoteOutcome, Box<RemoteFailure>> {
    run_remote_with_options(
        preview,
        PullStrategy::FastForwardOnly,
        &PushOptions::default(),
    )
}

pub fn run_remote_with_options(
    preview: &RemotePreview,
    pull: PullStrategy,
    push: &PushOptions,
) -> Result<RemoteOutcome, Box<RemoteFailure>> {
    let mut noop = |_: RemoteProgress| {};
    run_remote_with_progress(preview, pull, push, &mut noop)
}

pub fn run_remote_with_progress(
    preview: &RemotePreview,
    pull: PullStrategy,
    push: &PushOptions,
    on_progress: &mut dyn FnMut(RemoteProgress),
) -> Result<RemoteOutcome, Box<RemoteFailure>> {
    verify_preview(preview)?;
    match preview.kind {
        RemoteOperation::Pull => run_pull(preview, pull, on_progress),
        RemoteOperation::Push => {
            run_push(preview, push, on_progress).map_err(Box::<RemoteFailure>::from)
        }
    }
}

fn verify_preview(preview: &RemotePreview) -> Result<(), String> {
    let current = match (preview.kind, preview.is_current_branch) {
        (RemoteOperation::Pull, true) => preview_pull(preview.worktree()),
        (RemoteOperation::Pull, false) => {
            preview_pull_branch(preview.worktree(), preview.branch_ref())
        }
        (RemoteOperation::Push, true) => preview_push(preview.worktree()),
        (RemoteOperation::Push, false) => {
            preview_push_branch(preview.worktree(), preview.branch_ref())
        }
    }
    .map_err(|reason| {
        if is_zh() {
            format!("{}（{reason}）", stale())
        } else {
            format!("{} ({reason})", stale())
        }
    })?;
    if current != *preview {
        return Err(stale().into());
    }
    Ok(())
}

enum PullIntegration {
    Updated(String),
    Conflict,
}

fn integrate_pull(
    preview: &RemotePreview,
    oid: &str,
    strategy: PullStrategy,
) -> Result<PullIntegration, String> {
    if !preview.is_current_branch {
        if strategy != PullStrategy::FastForwardOnly {
            return Err(
                tr("非当前检出分支仅支持快进更新（--ff-only），请先检出该分支后再合并或变基", "A branch that is not checked out can only be fast-forwarded (--ff-only). Check it out first, then merge or rebase.").into(),
            );
        }
        return fast_forward_non_current(preview, oid).map(PullIntegration::Updated);
    }
    match strategy {
        PullStrategy::FastForwardOnly => fast_forward(preview, oid).map(PullIntegration::Updated),
        PullStrategy::Merge => integrate_pull_merge(preview, oid),
        PullStrategy::Rebase => integrate_pull_rebase(preview, oid),
    }
}

fn fast_forward_non_current(preview: &RemotePreview, oid: &str) -> Result<String, String> {
    let state = &preview.state;
    state.verify()?;
    if let Some(path) = checked_out_worktree_for_branch(state, &preview.branch_ref)? {
        let short = preview
            .branch_ref
            .to_string_lossy()
            .trim_start_matches("refs/heads/")
            .to_owned();
        return Err(if is_zh() {
            format!(
                "分支 {short} 已在工作树 {} 中检出，请切入该工作树执行拉取",
                crate::platform::display_path(&path).display()
            )
        } else {
            format!(
                "Branch {short} is checked out in worktree {}. Switch to that worktree to pull.",
                crate::platform::display_path(&path).display()
            )
        });
    }
    let old = preview.head_oid();
    if exact_ref_oid(state, &preview.branch_ref)? != old {
        return Err(stale().into());
    }
    if old == oid {
        return Ok(oid.to_owned());
    }
    if is_ancestor(state, old, oid)? {
        let output = run(state
            .command()
            .args(["update-ref", "--no-deref", "-m", "pull: fast-forward", "--"])
            .arg(&preview.branch_ref)
            .arg(oid)
            .arg(old))?;
        if !output.status.success() {
            return Err(operation_failure(
                tr(
                    "无法快进更新本地分支",
                    "Could not fast-forward the local branch",
                ),
                &output,
            ));
        }
        return Ok(oid.to_owned());
    }
    if is_ancestor(state, oid, old)? {
        return Ok(old.to_owned());
    }
    let short = preview
        .branch_ref
        .to_string_lossy()
        .trim_start_matches("refs/heads/")
        .to_owned();
    Err(if is_zh() {
        format!(
            "本地分支 {short} 与上游已分叉，无法在不检出的情况下快进更新，请先检出该分支后选择合并（Merge）或变基（Rebase）拉取"
        )
    } else {
        format!(
            "Local branch {short} has diverged from its upstream, so it cannot be fast-forwarded without checking it out. Check it out first, then pull with Merge or Rebase."
        )
    })
}

fn integrate_pull_merge(preview: &RemotePreview, oid: &str) -> Result<PullIntegration, String> {
    let state = &preview.state;
    state.verify()?;
    let mut command = state.command();
    use_stored_history(&mut command);
    // 清空当前分支可能配置的 `branch.<name>.mergeoptions`，避免意外触发 --squash 或 --ff-only。
    if let Ok(name) = branch_name(preview.branch_ref()) {
        let mut clear_opt = OsString::from("branch.");
        clear_opt.push(&name);
        clear_opt.push(".mergeoptions=");
        command.arg("-c").arg(clear_opt);
    }
    let output = run(command.env("GIT_EDITOR", "true").env("LC_ALL", "C").args([
        "-c",
        "core.editor=true",
        "-c",
        "submodule.recurse=false",
        "merge",
        "--no-edit",
        "--no-overwrite-ignore",
        "--",
        oid,
    ]))?;
    if output.status.success() {
        return Ok(PullIntegration::Updated(commit_oid(
            &state.target.root,
            preview.branch_ref(),
        )?));
    }
    if state.identity.git_dir.join("MERGE_HEAD").exists()
        || crate::merge_ops::read_state(&state.target)?.is_some()
    {
        return Ok(PullIntegration::Conflict);
    }
    Err(operation_failure(
        tr("无法合并上游提交", "Could not merge the upstream commits"),
        &output,
    ))
}

fn integrate_pull_rebase(preview: &RemotePreview, oid: &str) -> Result<PullIntegration, String> {
    let state = &preview.state;
    state.verify()?;
    let mut command = state.command();
    use_stored_history(&mut command);
    let output = run(command
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.editor=true",
            "-c",
            "submodule.recurse=false",
            "rebase",
            "--autostash",
            "--",
            oid,
        ]))?;
    if output.status.success() {
        return Ok(PullIntegration::Updated(commit_oid(
            &state.target.root,
            preview.branch_ref(),
        )?));
    }
    if state.identity.git_dir.join("rebase-merge").exists()
        || state.identity.git_dir.join("rebase-apply").exists()
    {
        return Ok(PullIntegration::Conflict);
    }
    // 识别 `--autostash` 弹出冲突：Rebase 本体已完成并移除了 rebase-merge，但弹出暂存的本地改动发生冲突。
    let stderr_text = String::from_utf8_lossy(&output.stderr);
    let has_unmerged = run(state.command().args(["ls-files", "--unmerged", "-z", "--"]))
        .ok()
        .is_some_and(|out| out.status.success() && !out.stdout.is_empty());
    if has_unmerged
        || stderr_text.contains("Applying autostash resulted in conflicts")
        || stderr_text.contains("autostash")
    {
        return Err(
            tr("变基已完成，但恢复自动暂存（autostash）的本地改动时发生冲突，请在 Commit 面板解决冲突并检查工作区", "Rebase finished, but restoring your autostashed local changes caused conflicts. Resolve them in the Commit panel and check the working tree.")
                .into(),
        );
    }
    Err(operation_failure(
        tr(
            "无法变基到上游提交",
            "Could not rebase onto the upstream commits",
        ),
        &output,
    ))
}

fn run_pull(
    preview: &RemotePreview,
    strategy: PullStrategy,
    on_progress: &mut dyn FnMut(RemoteProgress),
) -> Result<RemoteOutcome, Box<RemoteFailure>> {
    if preview.endpoint.is_none() {
        on_progress(RemoteProgress {
            percent: None,
            detail: integrate_stage_label(strategy).to_owned(),
        });
        let oid = exact_ref_oid(&preview.state, &preview.remote_ref)?;
        return match integrate_pull(preview, &oid, strategy)? {
            PullIntegration::Updated(head_oid) => Ok(RemoteOutcome::Pulled {
                head_oid,
                fetched: None,
            }),
            PullIntegration::Conflict => Ok(RemoteOutcome::PulledWithConflict {
                strategy,
                fetched: None,
            }),
        };
    }
    let state = &preview.state;
    let tracking_before = preview
        .tracking_ref
        .as_deref()
        .map(|reference| optional_tracking_oid(state, reference))
        .transpose()?
        .flatten();
    let temporary_ref = format!("refs/githalo/pull/{}", operation_id());
    let mut fetched = None;
    on_progress(RemoteProgress {
        percent: None,
        detail: tr(
            tr(
                "正在连接远端并拉取数据…",
                "Connecting to the remote and fetching...",
            ),
            "Connecting to remote…",
        )
        .to_owned(),
    });
    let result = fetch_for_pull(preview, &temporary_ref, on_progress).and_then(|oid| {
        // Network I/O can outlast a checkout, a commit, or a configuration edit.
        verify_preview(preview)?;
        fetched = match preview.tracking_ref.as_deref() {
            Some(reference)
                if update_tracking_ref(state, reference, &oid, tracking_before.as_deref())? =>
            {
                Some(FetchOutcome::Fetched {
                    config: UpstreamConfig {
                        remote: preview.remote.clone(),
                        merge_ref: preview.remote_ref.clone(),
                    },
                    tracking_ref: reference.to_os_string(),
                    oid: oid.clone(),
                })
            }
            _ => None,
        };
        on_progress(RemoteProgress {
            percent: None,
            detail: integrate_stage_label(strategy).to_owned(),
        });
        integrate_pull(preview, &oid, strategy)
    });
    let cleanup = checked(
        state
            .command()
            .args(["update-ref", "--no-deref", "-d", &temporary_ref]),
        tr(
            "无法清理拉取使用的临时引用",
            "Could not clean up the temporary refs used for the fetch",
        ),
    );
    match (result, cleanup) {
        (Ok(PullIntegration::Updated(head_oid)), Ok(_)) => {
            Ok(RemoteOutcome::Pulled { head_oid, fetched })
        }
        (Ok(PullIntegration::Conflict), Ok(_)) => {
            Ok(RemoteOutcome::PulledWithConflict { strategy, fetched })
        }
        (Ok(PullIntegration::Updated(oid)), Err(cleanup)) => Err(Box::new(RemoteFailure {
            message: if is_zh() {
                format!("已拉取至提交 {oid}。{cleanup}")
            } else {
                format!("Fetched up to commit {oid}. {cleanup}")
            },
            fetched,
        })),
        (Ok(PullIntegration::Conflict), Err(cleanup)) => Err(Box::new(RemoteFailure {
            message: if is_zh() {
                format!("拉取已产生冲突，请在冲突横幅中处理。{cleanup}")
            } else {
                format!("The pull caused conflicts. Resolve them in the conflict banner. {cleanup}")
            },
            fetched,
        })),
        (Err(reason), Ok(_)) => Err(Box::new(RemoteFailure {
            message: reason,
            fetched,
        })),
        (Err(reason), Err(cleanup)) => Err(Box::new(RemoteFailure {
            message: if is_zh() {
                format!("{reason}。{cleanup}")
            } else {
                format!("{reason}. {cleanup}")
            },
            fetched,
        })),
    }
}

fn integrate_stage_label(strategy: PullStrategy) -> &'static str {
    match strategy {
        PullStrategy::FastForwardOnly => tr(
            tr(
                "正在快进更新本地分支…",
                "Fast-forwarding the local branch...",
            ),
            "Fast-forwarding local branch…",
        ),
        PullStrategy::Merge => tr(
            tr("正在合并远端提交…", "Merging remote commits..."),
            "Merging remote commits…",
        ),
        PullStrategy::Rebase => tr(
            tr(
                "正在变基到上游提交…",
                "Rebasing onto the upstream commits...",
            ),
            "Rebasing onto upstream…",
        ),
    }
}

fn fetch_for_pull(
    preview: &RemotePreview,
    temporary_ref: &str,
    on_progress: &mut dyn FnMut(RemoteProgress),
) -> Result<String, String> {
    let endpoint = preview.endpoint.as_ref().expect("remote Pull endpoint");
    let mut command = preview.state.command();
    pin_endpoint(&mut command, preview, endpoint);
    use_stored_history(&mut command);
    command
        .env("LC_ALL", "C")
        .args([
            "-c",
            "http.lowSpeedLimit=1000",
            "-c",
            "http.lowSpeedTime=30",
            "fetch",
            "--progress",
            "--porcelain",
            "--no-tags",
            "--no-prune",
            "--no-prune-tags",
            "--no-recurse-submodules",
            "--no-update-head-ok",
            "--no-auto-maintenance",
            "--no-write-commit-graph",
            "--no-write-fetch-head",
            "--refmap=",
            "--upload-pack",
        ])
        .arg(
            endpoint
                .pack
                .as_deref()
                .unwrap_or_else(|| OsStr::new("git-upload-pack")),
        );
    let mut refspec = preview.remote_ref.clone();
    refspec.push(":");
    refspec.push(temporary_ref);
    command.arg("--").arg(&preview.remote).arg(refspec);
    // Exclude Git's abbreviation fallbacks if the exact source was deleted.
    for (prefix, suffix) in [
        ("^refs/", ""),
        ("^refs/tags/", ""),
        ("^refs/heads/", ""),
        ("^refs/remotes/", ""),
        ("^refs/remotes/", "/HEAD"),
    ] {
        command.arg(config_key(prefix, &preview.remote_ref, suffix));
    }
    let output = run_streaming_progress(&mut command, on_progress)?;
    if !output.status.success() {
        return Err(redact_error(
            &failure(
                tr("无法拉取上游引用", "Could not fetch the upstream ref"),
                &output,
            ),
            endpoint,
        ));
    }
    exact_ref_oid(&preview.state, OsStr::new(temporary_ref))
}

fn update_tracking_ref(
    state: &WorktreeState,
    reference: &OsStr,
    oid: &str,
    before: Option<&str>,
) -> Result<bool, String> {
    let current = optional_tracking_oid(state, reference)?;
    if current.as_deref() == Some(oid) {
        return Ok(true);
    }
    if current.as_deref() != before {
        // A concurrent refresh owns this observation. Keep its tracking ref.
        return Ok(false);
    }
    let zero = "0".repeat(oid.len());
    let output = run(state
        .command()
        .args([
            "update-ref",
            "--no-deref",
            "-m",
            "pull: fetch upstream",
            "--",
        ])
        .arg(reference)
        .arg(oid)
        .arg(before.unwrap_or(&zero)))?;
    if output.status.success() {
        return Ok(true);
    }
    let current = optional_tracking_oid(state, reference)?;
    if current.as_deref() == before {
        return Err(failure(
            tr("无法更新跟踪引用", "Could not update the tracking ref"),
            &output,
        ));
    }
    Ok(current.as_deref() == Some(oid))
}

fn run_push(
    preview: &RemotePreview,
    options: &PushOptions,
    on_progress: &mut dyn FnMut(RemoteProgress),
) -> Result<RemoteOutcome, String> {
    let endpoint = preview.endpoint.as_ref().expect("Push endpoint");
    let push_oid = match options.up_to_oid.as_deref() {
        Some(raw) => {
            if !is_oid(raw.as_bytes()) {
                return Err(tr(
                    "指定的推送上界提交 ID 无效",
                    "The given push upper-bound commit ID is invalid",
                )
                .into());
            }
            let resolved = commit_oid(&preview.state.target.root, OsStr::new(raw))?;
            let mut ancestor = preview.state.command();
            use_stored_history(&mut ancestor);
            let check =
                run(ancestor.args(["merge-base", "--is-ancestor", &resolved, preview.head_oid()]))?;
            if !check.status.success() {
                return Err(tr("所选提交不在当前分支的历史祖先链中，无法作为推送上界", "The selected commit is not an ancestor of the current branch, so it cannot be the push upper bound").into());
            }
            resolved
        }
        None => preview.head_oid().to_owned(),
    };
    on_progress(RemoteProgress {
        percent: None,
        detail: tr(
            tr(
                "正在连接远端并推送提交…",
                "Connecting to the remote and pushing commits...",
            ),
            "Connecting to remote…",
        )
        .to_owned(),
    });
    let mut command = preview.state.command();
    pin_endpoint(&mut command, preview, endpoint);
    use_stored_history(&mut command);
    let mut refspec = OsString::from(&push_oid);
    refspec.push(":");
    refspec.push(&preview.remote_ref);
    command.env("LC_ALL", "C").args([
        "-c",
        "http.lowSpeedLimit=1000",
        "-c",
        "http.lowSpeedTime=30",
        "push",
        "--progress",
        "--porcelain",
        "--no-force",
    ]);
    if options.force_with_lease {
        if preview.tracking_ref.is_none() {
            return Err(tr("当前远端未配置本地跟踪引用，无法安全使用 Force-with-lease", "The remote has no local tracking ref configured, so Force-with-lease cannot be used safely").into());
        }
        // 使用预览期固化的跟踪引用 OID；若尚无本地跟踪记录则以空期望值要求远端引用不存在，绝不降级为无保护强推。
        let mut lease = OsString::from("--force-with-lease=");
        lease.push(&preview.remote_ref);
        lease.push(":");
        if let Some(expected_oid) = preview.expected_tracking_oid.as_deref() {
            lease.push(expected_oid);
        }
        command.arg(lease);
        command.arg("--force-if-includes");
    } else {
        command.arg("--no-force-with-lease");
        command.arg("--no-force-if-includes");
    }
    command
        .args([
            "--no-mirror",
            "--no-follow-tags",
            "--no-recurse-submodules",
            "--no-prune",
            "--receive-pack",
        ])
        .arg(
            endpoint
                .pack
                .as_deref()
                .unwrap_or_else(|| OsStr::new("git-receive-pack")),
        )
        .arg("--")
        .arg(&preview.remote)
        .arg(refspec);
    let output = run_streaming_progress(&mut command, on_progress)?;
    if !output.status.success() {
        let reason = failure(tr("推送失败", "Push failed"), &output);
        if let Some(detail) = output
            .stdout
            .split(|&byte| byte == b'\n')
            .filter(|line| line.starts_with(b"!\t"))
            .find_map(|line| line.split(|&byte| byte == b'\t').nth(2))
        {
            let detail = String::from_utf8_lossy(detail);
            let text = if is_zh() {
                format!("{detail}。{reason}")
            } else {
                format!("{detail}. {reason}")
            };
            return Err(redact_error(&text, endpoint));
        }
        return Err(redact_error(&reason, endpoint));
    }
    Ok(RemoteOutcome::Pushed)
}

const PROGRESS_THROTTLE: Duration = Duration::from_millis(120);
const MAX_ERROR_STDERR_BYTES: usize = 64 * 1024;

/// Spawn a Git remote command, read stdout & stderr concurrently without pipe deadlocks, emit
/// throttled progress snapshots from stderr `\r`/`\n` chunks, and strip transient progress bars
/// from the returned `Output.stderr` so error messages stay clean.
fn run_streaming_progress(
    command: &mut Command,
    on_progress: &mut dyn FnMut(RemoteProgress),
) -> Result<Output, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.git_spawn().map_err(|e| e.to_string())?;
    let mut stdout_pipe = child.stdout.take().expect("piped Git stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped Git stderr");

    std::thread::scope(|scope| {
        let stdout_thread = scope.spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buf);
            buf
        });

        let mut error_stderr = Vec::new();
        let mut line_buf = Vec::with_capacity(256);
        let mut chunk = [0u8; 4096];
        let mut last_emit: Option<Instant> = None;
        let mut last_sent: Option<RemoteProgress> = None;

        let mut handle_line = |raw: &[u8], is_cr: bool| {
            let text = String::from_utf8_lossy(raw);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            if let Some(progress) = parse_git_progress_line(trimmed) {
                let now = Instant::now();
                let changed = last_sent.as_ref() != Some(&progress);
                let stage_changed = last_sent.as_ref().is_none_or(|prev| {
                    prev.percent.is_some() != progress.percent.is_some()
                        || progress.percent == Some(100)
                });
                let due = last_emit.is_none_or(|t| now.duration_since(t) >= PROGRESS_THROTTLE);
                if changed && (due || stage_changed) {
                    on_progress(progress.clone());
                    last_emit = Some(now);
                    last_sent = Some(progress);
                }
            } else if !is_cr {
                if error_stderr.len() + trimmed.len() + 1 > MAX_ERROR_STDERR_BYTES {
                    let drop_len = (error_stderr.len() + trimmed.len() + 1)
                        .saturating_sub(MAX_ERROR_STDERR_BYTES);
                    let mut keep_from = drop_len.min(error_stderr.len());
                    // 对齐 UTF-8 字符边界（跳过多字节续字节 0x80..0xC0），防止错误文本截断产生乱码。
                    while keep_from < error_stderr.len() && (error_stderr[keep_from] & 0xC0) == 0x80
                    {
                        keep_from += 1;
                    }
                    error_stderr.drain(..keep_from);
                }
                error_stderr.extend_from_slice(trimmed.as_bytes());
                error_stderr.push(b'\n');
            }
        };

        loop {
            match stderr_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    for &byte in &chunk[..n] {
                        if byte == b'\r' || byte == b'\n' {
                            handle_line(&line_buf, byte == b'\r');
                            line_buf.clear();
                        } else if line_buf.len() < 1024 {
                            line_buf.push(byte);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if !line_buf.is_empty() {
            handle_line(&line_buf, false);
        }

        let status = child.wait().map_err(|e| e.to_string())?;
        let stdout = stdout_thread.join().unwrap_or_default();
        Ok(Output {
            status,
            stdout,
            stderr: error_stderr,
        })
    })
}

/// Parse standard Git `--progress` lines (both local and `remote:` prefixed) into concise
/// localized progress text and an optional `0..=100` percentage.
fn parse_git_progress_line(line: &str) -> Option<RemoteProgress> {
    let cleaned = line.strip_prefix("remote:").unwrap_or(line).trim();
    let (prefix, zh_stage, en_stage) = [
        (
            "Receiving objects:",
            tr("接收对象", "Receiving objects"),
            "Receiving objects",
        ),
        (
            "Resolving deltas:",
            tr("处理增量", "Resolving deltas"),
            "Resolving deltas",
        ),
        (
            "Writing objects:",
            tr("写入对象", "Writing objects"),
            "Writing objects",
        ),
        (
            "Compressing objects:",
            tr("压缩对象", "Compressing objects"),
            "Compressing objects",
        ),
        (
            "Counting objects:",
            tr("统计对象", "Counting objects"),
            "Counting objects",
        ),
        (
            "Enumerating objects:",
            tr("枚举对象", "Enumerating objects"),
            "Enumerating objects",
        ),
        (
            "Unpacking objects:",
            tr("解包对象", "Unpacking objects"),
            "Unpacking objects",
        ),
        (
            "Updating files:",
            tr("更新文件", "Updating files"),
            "Updating files",
        ),
    ]
    .into_iter()
    .find_map(|(key, zh, en)| cleaned.strip_prefix(key).map(|rest| (rest.trim(), zh, en)))?;

    let stage = if is_zh() { zh_stage } else { en_stage };
    let rest_no_done = prefix.trim_end_matches(", done.").trim();
    let percent = rest_no_done
        .split_once('%')
        .and_then(|(num, _)| num.trim().parse::<u8>().ok())
        .map(|p| p.min(100));

    let detail = if rest_no_done.is_empty() {
        format!("{stage}…")
    } else {
        // Normalize Git's `, 4.12 MiB | 2.10 MiB/s` spacing into compact middle-dot separators.
        let compact = rest_no_done
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(" | ", " · ")
            .replace(", ", " · ");
        format!("{stage} {compact}")
    };

    Some(RemoteProgress { percent, detail })
}

fn pin_endpoint(command: &mut Command, preview: &RemotePreview, endpoint: &RemoteEndpoint) {
    // Reset Git's multi-valued URL setting, then resolve a unique alias to
    // the already resolved URL. This keeps the real remote name for hooks
    // without reapplying a different insteadOf rule to the pinned endpoint.
    let alias = OsString::from(format!("githalo:preview-{}", operation_id()));
    let rewrite = config_key("url.", &endpoint.url, ".insteadof");
    let url_key = remote_key(
        &preview.remote,
        match preview.kind {
            RemoteOperation::Pull => ".url",
            RemoteOperation::Push => ".pushurl",
        },
    );
    let mirror = remote_key(&preview.remote, ".mirror");
    command_config(
        command,
        &[
            (&rewrite, &alias),
            (&url_key, OsStr::new("")),
            (&url_key, &alias),
            (&mirror, OsStr::new("false")),
        ],
    );
}

fn command_config(command: &mut Command, entries: &[(&OsStr, &OsStr)]) {
    command.env("GIT_CONFIG_COUNT", entries.len().to_string());
    let mut extra_vars = Vec::with_capacity(entries.len() * 2);
    for (index, (key, value)) in entries.iter().enumerate() {
        let key_var = format!("GIT_CONFIG_KEY_{index}");
        let val_var = format!("GIT_CONFIG_VALUE_{index}");
        command.env(&key_var, key);
        command.env(&val_var, value);
        extra_vars.push(key_var);
        extra_vars.push(val_var);
    }
    crate::wsl::append_wslenv(command, &extra_vars);
}

fn use_stored_history(command: &mut Command) {
    // Local replacement refs and grafts can make diverged commits appear
    // related. Fast-forward checks must use the parents stored in the objects.
    let null_device = if cfg!(windows) && !crate::wsl::is_wsl_command(command) {
        "NUL"
    } else {
        "/dev/null"
    };
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", null_device)
        .args(["-c", "advice.graftFileDeprecated=false"]);
}

fn redact_error(reason: &str, endpoint: &RemoteEndpoint) -> String {
    reason.replace(
        &*endpoint.url.to_string_lossy(),
        &endpoint.display.to_string_lossy(),
    )
}

fn operation_id() -> String {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{}-{now}-{sequence}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_progress_lines_and_ignores_regular_errors() {
        let recv =
            parse_git_progress_line("Receiving objects:  45% (1200/2666), 4.12 MiB | 2.10 MiB/s")
                .expect("receiving progress");
        assert_eq!(recv.percent, Some(45));
        assert!(recv.detail.contains("45%"));
        assert!(recv.detail.contains("4.12 MiB"));

        let remote_count =
            parse_git_progress_line("remote: Compressing objects: 100% (42/42), done.")
                .expect("remote compressing progress");
        assert_eq!(remote_count.percent, Some(100));
        assert!(!remote_count.detail.contains("done."));

        let write =
            parse_git_progress_line("Writing objects:  68% (340/500), 1.85 MiB | 920 KiB/s")
                .expect("writing progress");
        assert_eq!(write.percent, Some(68));
        assert!(write.detail.contains("68%"));

        assert!(parse_git_progress_line("fatal: could not read Username").is_none());
        assert!(parse_git_progress_line("To ssh://example.com/repo.git").is_none());
    }
}
