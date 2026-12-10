//! Optional end-to-end regression on an installed WSL2 distribution.
//! Run with GITHALO_TEST_WSL_DISTRO set, then:
//! cargo test --test integration wsl_live -- --ignored --test-threads=1

use std::{fs, path::Path, process::Command};

use githalo::{
    git, history, repo_admin,
    staging::{self, CommitScope, DiffSide},
    worktree::{WorktreeId, WorktreeTarget},
    wsl,
};

fn linux_git(distro: &str, root: &Path, args: &[&str]) -> Vec<u8> {
    // Independent oracle: bypass GitHalo forwarding and use the real Linux index.
    let output = Command::new("wsl.exe")
        .args(["-d", distro, "--cd", "/", "--exec", "git", "-C"])
        .arg(wsl::to_wsl_arg_path(distro, root))
        .args(args)
        .env_remove("WSLENV")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
#[ignore = "requires an installed WSL2 distribution and GITHALO_TEST_WSL_DISTRO"]
fn real_wsl_preserves_unset_git_environment_for_diff_index_and_commit() {
    let distro = std::env::var("GITHALO_TEST_WSL_DISTRO")
        .expect("set GITHALO_TEST_WSL_DISTRO to an installed test distribution");
    let temp = tempfile::Builder::new()
        .prefix("githalo-wsl-env-")
        .tempdir_in(format!(r"\\wsl.localhost\{distro}\tmp"))
        .unwrap();
    let root =
        repo_admin::init_repository(&temp.path().join("中文 &% repo"), Some("main")).unwrap();
    linux_git(&distro, &root, &["config", "user.name", "WSL Regression"]);
    linux_git(
        &distro,
        &root,
        &["config", "user.email", "wsl-test@example.invalid"],
    );
    linux_git(&distro, &root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("中文.txt"), "before\n").unwrap();
    linux_git(&distro, &root, &["add", "."]);
    linux_git(
        &distro,
        &root,
        &["commit", "-m", "Seed environment regression"],
    );

    let target = WorktreeTarget {
        id: WorktreeId::new(1).unwrap(),
        root,
        path_revision: 1,
    };
    assert_eq!(
        git::read_local_changes_count(&target.root).unwrap().files,
        0
    );
    let commits = history::recent(&target.root).unwrap();
    let files = history::changed_files(&target.root, &commits[0].oid).unwrap();
    let patch = history::file_diff(&target.root, &commits[0].oid, &files[0]).unwrap();
    assert!(patch.contains("+before"), "{patch}");

    fs::write(target.root.join("中文.txt"), "before\nafter 中文\n").unwrap();
    let changes = staging::changes(&target).unwrap();
    assert!(changes.staged.is_empty());
    assert_eq!(changes.unstaged.len(), 1);
    let diff = staging::diff(&changes, DiffSide::Unstaged, &changes.unstaged[0]).unwrap();
    assert!(diff.text.contains("+after 中文"));
    staging::update_index(&target, &diff, &[]).unwrap();
    let changes = staging::changes(&target).unwrap();
    assert_eq!(changes.staged.len(), 1);
    assert!(changes.unstaged.is_empty());
    assert_eq!(
        linux_git(
            &distro,
            &target.root,
            &["diff", "--cached", "--name-only", "-z"]
        ),
        "中文.txt\0".as_bytes()
    );
    let preview = staging::prepare_commit(&target, &changes, CommitScope::AllStaged).unwrap();
    let oid = staging::commit(&target, &preview, "Verify WSL environment forwarding").unwrap();
    assert_eq!(
        String::from_utf8(linux_git(&distro, &target.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim(),
        oid
    );
    assert_eq!(
        linux_git(&distro, &target.root, &["show", "HEAD:中文.txt"]),
        "before\nafter 中文\n".as_bytes()
    );
    assert!(linux_git(&distro, &target.root, &["status", "--porcelain"]).is_empty());
    assert_eq!(
        git::read_local_changes_count(&target.root).unwrap().files,
        0
    );
    let clean = staging::changes(&target).unwrap();
    assert!(clean.staged.is_empty() && clean.unstaged.is_empty());
}
