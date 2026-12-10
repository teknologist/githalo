<p align="center">
  <img src="docs/design/githalo-logo.svg" width="120" height="120" alt="GitHalo Logo" />
</p>

<h1 align="center">GitHalo</h1>

<p align="center">
  <strong>A fast, native desktop Git client built with Rust and GPUI.</strong><br />
  Complete JetBrains-style Git workflows, a multi-repo grouped sync dashboard, and instant diffs even on massive multi-hunk files — without JVM or Electron overhead.
</p>

<p align="center">
  <strong>English</strong> · <a href="README_ZH.md">简体中文</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024%20Edition-orange?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/UI-GPUI%20(GPU%20Accelerated)-2ea043" alt="GPUI" />
  <img src="https://img.shields.io/badge/License-Apache--2.0-blue" alt="Apache-2.0 License" />
  <img src="https://img.shields.io/badge/macOS-Apple%20Silicon%20%26%20Intel-1f6feb?logo=apple" alt="macOS Apple Silicon & Intel" />
  <img src="https://img.shields.io/badge/Windows-x64%20%26%20WSL2-0078d4?logo=windows" alt="Windows x64 & WSL2" />
  <img src="https://img.shields.io/badge/Tests-330%2B%20Passing-brightgreen" alt="330+ Tests Passing" />
</p>

---

<p align="center">
  <img src="docs/screenshots/en-dashboard.png" alt="GitHalo Multi-Repo Grouped Sync Board, Nested Sub-Repositories, and Antialiased Commit Graph" width="100%" />
</p>

## Why GitHalo?

Modern developers rarely work on a single repository. Between microservices, frontend/backend splits, shared libraries, and multiple `git worktree` checkouts, choosing a desktop Git client usually forces an uncomfortable trade-off:

- **JVM & Electron clients** offer rich visuals, yet consume hundreds of megabytes to gigabytes of RAM, lag across large multi-repo workspaces, and frequently freeze when opening heavily modified files with tens of thousands of diff lines.
- **Lightweight open-source GUIs** stay minimal, but drop out when you need interactive rebase, a built-in 3-way conflict editor, hunk-level partial commits, or an independent patch shelf.
- **Fast native clients** are largely closed-source and locked behind paid subscriptions.

**GitHalo** bridges that gap: an open-source, GPU-accelerated native desktop client written from scratch in **Rust + GPUI** (the same rendering engine powering [Zed](https://github.com/zed-industries/zed)), combining a **multi-repo sync cockpit** with **full professional Git workflows** and **100% native Git CLI compatibility**.

### At a Glance

| Capability | GitHalo | Rebased / IntelliJ Git | GitKraken | Fork / Sublime Merge | GitHub Desktop |
| --- | :---: | :---: | :---: | :---: | :---: |
| **Open Source & Free** | Apache-2.0 | Apache-2.0 | Proprietary | Proprietary | MIT |
| **Engine & Rendering** | **Rust + GPUI (GPU)** | JVM | Electron | Native / C++ | Electron |
| **Multi-Repo Grouped Sync Board (`↓ / ↑`)** | **Built-in** | Single project | Favorites | Tabs | Single repo |
| **Async Nested Repo Discovery & Sub-Tree** | **Built-in** | Flat roots | None | None | None |
| **Drag-and-Drop Folder & Group Import** | **Built-in** | Manual | Basic | Basic | Basic |
| **First-Class Git Worktrees** | **Full (Top-Level Tab + Sync)** | Full | Limited | Limited | None |
| **Hunk Staging & Partial Hunk Commit** | **Full** | Full | Pro | Full | Line-level |
| **Interactive Rebase & 3-Way Resolver** | **Full** | Full | Pro | Full | None |
| **Independent Patch Shelf (Non-Stash)** | **Full** | Full | None | None | None |
| **Large Multi-Hunk & Full-File Diff** | **Instant (~52 ms) + Fullscreen** | Full | Often lags | Fast | Basic |
| **Multi-Commit Net Diff & Batch Ops** | **Full (Batch CLI)** | Full | Limited | Full | None |
| **Native Git CLI & Per-Repo Git Binary** | **100% Native + Per-Repo** | Native | libgit2 | Native | Native |
| **Windows WSL2 Native Git Routing** | **Built-in (`wsl.exe` Auto)** | Partial | Slow / Limited | Limited | Limited |
| **Cross-Platform Native** | **macOS (Apple Silicon & Intel) & Windows x64 + WSL2** | JVM | Electron | Native / C++ | Electron |
| **Bilingual UI (English & Chinese)** | **Built-in** | Plugin | English | English | English |

---

## Core Highlights

### 1. Multi-Repo Sync Cockpit, Nested Sub-Repos & First-Class Worktrees
- **Business-Oriented Repo Groups & Drag-and-Drop**: Organize repositories into custom groups (one repo can belong to multiple groups with shared live state). Drag single or multiple local folders straight from Finder / File Explorer onto any group (or onto the empty list area), drag rows between groups in-app, and see live totals even when collapsed.
- **Async Nested Repository Discovery & Collapsible Sub-Trees**: Add a parent repo that contains dozens of nested service repos underneath — GitHalo adds the parent immediately with zero wait, then runs a pruned, low-priority background scan (skipping `node_modules`, `target`, symlinks, and stopping at `.git` roots). Adopt discovered sub-repos via a clean checklist modal either as a **collapsible sub-tree under the parent** (double-click the parent row or click its count pill to toggle, with aggregated sync badges & one-click `Fetch Repo & All Nested`) or into a new group. Every sub-repo gets 100% first-class Git capabilities.
- **Smart Container Folder Import**: Drop a plain non-Git parent folder containing multiple Git repositories — GitHalo automatically scans it in the background and offers one-click grouped import by folder name.
- **Zero-Noise Live Sync Status, Quick Filters & Adaptive Sidebar Counters**: Filter the repository board instantly by **`All` / `Changes` / `Sync`**, surface compact color-coded `↓ behind` / `↑ ahead` pills, local change counts, and `{n} wt` linked-worktree badges only when present (eliminating `0 / 0` noise), while the segmented sidebar tabs (`Repos` / `Commit` / `Worktree` / `Stash`, with `Stash` housing a unified `Stash | Shelf` switcher) display adaptive status pills/dots backed by stale-while-revalidate silent window-focus refresh — staying crisp without ellipsis across sidebar widths.
- **Concurrent, Fault-Isolated Refresh & Silent Periodic Auto-Fetch**: Fetch a single repository, a parent with all its nested sub-repos, or an entire group in the background with concurrency limiting and request deduplication, or enable **silent periodic automatic Fetch** with configurable intervals, scope, and failure backoff. Offline, HTTP 401, or stopped-WSL repositories never block healthy ones and can be retried individually.
- **Snapshot-Verified Async Ownership**: Every background read/write is bound to its originating worktree, branch, and upstream. Switching repositories or branches mid-flight never leaks stale results or overwrites another workspace's draft.
- **First-Class Git Worktree Workspace & One-Click Sync**: Dedicated top-level **`Worktree`** tab (`⌘4` / `Ctrl+4`) designed for parallel workflows and AI coding agents — switch seamlessly into any linked worktree to inspect its Log, Commit, Diff, and Branches without polluting the repository tree (featuring a top-bar `WT · <name>` identity pill with one-click exit, parent row `{n} wt` counters, and automatic stale-path self-healing). Monitor local change counts and `↓ / ↑` divergence from the main worktree, and run one-click **Sync with Main Worktree** (smart strategy selection across Fast-Forward / Rebase `--autostash` / Merge, switchable upstream base when main is ahead of remote, isolated execution in the target worktree, and automatic handoff to Commit's 3-way resolver on conflict).

### 2. Complete Professional Git Workflows
- **Dual-Mode Commit Tree & Precision Staging**: Choose between the default **Merged View** — which uses pure-UI checkboxes for zero-pollution atomic commits and distinguishes untracked files with an orange `U` badge without jumping rows on check — or the classic **Staged / Unstaged** dual view (tri-state checkboxes wired directly to the Git index with partial-hunk indeterminate `−` state). Includes a 7-action toolbar, right-click to add to `.gitignore` / rollback / shelve / open in editor, resizable commit box, message history, and `⌘Enter` / `Ctrl+Enter` instant commit (with optional review dialog, `-s` Signed-off-by, `--no-verify`, and Conventional Commit prefixes).
- **Dual-Mode Branches & Tags Tree (Sidebar Drawer + `⌘B` Standalone Column)**: Browse `HEAD`, `Local`, `Remote`, and `Tags` (enabled by default) either inside the **resizable bottom sidebar drawer** (enabled by default for a clean 3-column layout) or expanded as a **standalone Log side column (`⌘B`)**. Features `/` directory grouping, favorites pinning, real-time filtering, click-to-filter or navigate Log history, and full branch context actions (checkout remote tracking branch, Checkout & Rebase, Compare, Diff with Working Tree, rename `F2`, delete).
- **Repository switcher and More Actions**: Click the repository name to search every registered worktree by name, path or branch. Recent worktrees appear first. Open **···** or press `⇧⌘P` to find Git commands and application settings.
- **Interactive Rebase & Guided Recovery**: Visual Interactive Rebase (`Pick`, `Reword`, `Squash`, `Fixup`, `Drop`, reorder) plus standard Rebase (`--autostash`). Mid-operation conflict banners persist across restarts with `Continue`, `Skip`, and confirmed `Abort`.
- **Built-In 3-Way Conflict Resolver**: Inspect `Base`, `Yours`, and `Theirs` with operation-aware labels (Merge, Rebase, Cherry-pick, Revert), accept either or both sides, or edit the merged result directly in the built-in multi-line editor before staging.
- **Merge, Cherry-Pick, Reset & Revert**: Merge with fast-forward / `--no-ff` / `--ff-only` / `--squash`, Cherry-pick with `-x` and merge parent `-m`, Undo Commit (`--soft HEAD^`), Reset (`Soft` / `Mixed` / `Hard` / `Keep`), and Revert with full conflict recovery.
- **Unified Shelving — Stash & Independent Shelf** *(via the `Stash | Shelf` segmented switch in the `Stash` panel)*:
  - **Stash**: Inspect staged, unstaged, and untracked layers separately with per-file Diffs; Apply, Pop, Drop, or restore from original base into a new branch.
  - **Shelf**: Patch-based shelving stored under `<git-common-dir>/githalo-shelf/` without touching `refs/stash` — selectively shelve files, preview patches, unshelve (keep or remove), and delete.
- **Remotes, Branches, Tags & Smart Default Clone Directory**: Clone (with a configurable **default local clone directory** that auto-appends inferred repository names from HTTPS/SSH URLs), Init, manage multiple Remotes, configure branch upstream tracking (including one-click binding from the sidebar footer), create/push/delete lightweight & annotated Tags, Pull with strategy selection (`--ff-only`, `Merge`, `Rebase --autostash`), safe force push (`--force-with-lease`), and `Push up to commit`.
- **Global & Per-Repository Git Executable Routing**: Configure a global default Git binary or override specific repositories/parent directories with zero-disk-I/O longest-prefix routing, **automatic parent-to-subrepo inheritance**, and async version probing. On macOS/Unix GUI launches, GitHalo also augments `PATH` with common tool directories so Homebrew Git and `git-lfs` work out of the box.

### 3. Instant Large-File Diff, Fullscreen Full-File Viewer, Code Typography & Integrated Editor
- **Instant Large-File Side-by-Side Diff (Zero UI Freeze)**: Across Commit, Working Tree, Stash, and Shelf diffs, GitHalo renders viewport-virtualized diff text and word-level highlights **immediately**, then streams `syntect` TextMate syntax colors from a background thread pool with zero main-thread blocking. Separate left/right parse streams, per-hunk state resets, and scope-depth/time-budget circuit breakers guarantee that even massive 17,000+ line multi-hunk diffs or minified bundles open in milliseconds without ever freezing the UI.
- **Fullscreen Full-File Diff, Whitespace Controls & Smooth Navigation**: Clean three-tone semantics (modified blue, added green, removed rose) with centered dual line numbers, vector cubic-bezier connector bands, an interactive **draggable overview diff scrollbar**, synchronized horizontal scrolling, **free text selection & copy**, and `↑ / ↓` hunk jumping. Switch effortlessly between **Changes Only** and **Fullscreen Full-File Diff** (preserving every per-hunk stage/unstage/revert action and file stepper), toggle end-to-end `--ignore-all-space` (with automatic safety guardrails against partial-hunk index corruption), and visualize spaces/tabs/trailing whitespace via pure Canvas overlays that keep copied text 100% clean.
- **Lock-Free Code Typography Engine (`Code & Diff` Settings)**: Customize code font family (filtered to local monospace fonts), font size (`10–22px`, or live-zoom via `⌥⌘= / - / 0` · `Ctrl+Alt+= / - / 0`), line height (`Compact 1.45×` / `Standard 1.60×` / `Relaxed 1.75×`), tab width, and Diff/Editor defaults with a **real-time live Diff preview** — applied instantly across all Diffs, the built-in editor, Blame, and 3-way conflict views.
- **Flexible Commit Details Layout (Right or Bottom Widescreen Dock)**: Dock the Commit Details pane either on the right or **below the Commit Log in a widescreen split view** with a one-click header toggle and persisted splitter height.
- **Multi-Commit Selection, Net Diff & Batch Operations**: Select contiguous or non-contiguous commits in the Log (`Shift+Click`, `Cmd/Ctrl+Click`, `Shift+↑/↓`, `Cmd+A`) to inspect true net changes or aggregated diffs in milliseconds via batched single-process `git --stdin` pipelines — plus one-click batch Cherry-pick, Revert, Compare, and Copy, and async containing branches/tags badges on every commit.
- **Integrated Native Code Editor & Git Gutter**: Double-click any project file (with 30+ color-coded vector file icons) to open it directly in an editable GPUI code view featuring debounced async `syntect` syntax highlighting (50+ languages including embedded HTML `<style>`/`<script>`), undo/redo, smart indentation, IME input, in-file Find & Replace (`⌘F`/`⌥⌘F`), Go to Line (`⌘G`), Soft-Wrap, bookmarks (`F3`), **inline Git Blame gutter**, and **real-time Git change markers with single-hunk diff preview & undoable rollback**.
- **Antialiased Bezier Commit Graph, Fine-Grained Timestamps & Structured Search**: Curvature-continuous dual-cubic Bezier curves aligned to device pixels and cached as background-rasterized antialiased tiles (~11× faster curve drawing), double-ring `HEAD` markers, muted Conventional Commit prefixes, deterministic author initials avatars, and fine-grained relative timestamps (`Just now`, `N minutes ago`, `Today HH:MM`, `Yesterday HH:MM`, exact second-level hover tooltip, and zero-overhead minute-level refresh); filter by keywords or structured syntax (`author:`, `branch:`, `after:`, `before:`), and paginate seamlessly beyond the initial 200 commits.
- **File History, Blame & Revision Compare**: Open tabbed **File History / Line-by-Line Blame** right from the Diff header, or mark any commit as a comparison base to diff arbitrary revisions.

### 4. Built for Speed, Safety, Windows WSL2 & Native Desktop Craft
- **Performance-First Architecture & Live Pull/Push Progress**: Every Git subprocess, disk read, and syntax highlight pass runs off the UI thread with generation-based stale-task cancellation. Inline overlay menus eliminate popup focus/shader stutter, and Pull/Push run concurrently across independent repositories (with per-repo mutual exclusion) while streaming live `git --progress` phases & percentages to the top bar, progress banner, sidebar badges, and status bar.
- **Native Windows WSL2 Repository Support (`wsl.exe` Auto-Routing)**: Add WSL2 repositories via `\\wsl.localhost\<distro>\...` or `\\wsl$\<distro>\...` UNC paths — GitHalo detects them with zero disk I/O and routes every Git command directly to native Linux `git` inside the target distro via windowless `wsl.exe -d <distro> --exec`, avoiding cross-9P Windows `git.exe` slowdowns and line-ending/permission issues. Includes distro-native terminal launch, per-repo Linux Git executable overrides, `WSL2 (<distro>)` sidebar hover summaries, and graceful fault isolation if a distro is stopped.
- **Native Desktop Craft (macOS & Windows), Quiet Updates & Adaptive UI Scaling**: Complete 7-group native macOS application menu bar, native outbound folder drag from sidebar repos into Terminal/Finder/editors, Windows x64 native desktop integration (`Ctrl+` shortcuts, `%LOCALAPPDATA%\githalo`, and portable ZIP with SHA-256 verified self-updates), **quiet hourly background update checks** surfaced via an unobtrusive bottom-right indicator and download progress pill, unobtrusive status-bar hover previews, native pointer cursors, and persisted adaptive UI scaling (`90%`–`130%` via `⌘=` / `⌘-` / `⌘0` or `Ctrl+=` / `Ctrl+-` / `Ctrl+0`).
- **100% Native Git CLI Execution**: Because GitHalo invokes your system `git` binary instead of reimplementing Git via `libgit2`, your existing SSH agents, GPG signing, `pre-commit` / `pre-push` hooks, `.gitconfig` `includeIf` rules, and credential helpers work out of the box.
- **Explicit Confirmation Before Destructive or Remote Actions**: Commits, Pushes (clearly distinguishing fork push targets from pull upstreams), `--force-with-lease`, Hard Reset, and Abort dialogs always show the exact worktree, branch, target remote, and affected files before running.
- **Bilingual Out of the Box**: Automatically follows your OS language (English / Simplified Chinese) and can be switched in Preferences or via `GITHALO_LANG=en|zh`.

---

## Visual Walkthrough

<table>
  <tr>
    <td width="50%">
      <strong>First-Class Worktree Workspace</strong><br />
      Dedicated top-level Worktree tab with seamless context switching, <code>WT · &lt;name&gt;</code> identity pill, and live <code>• dirty</code> / <code>↓ behind</code> / <code>↑ ahead</code> counters relative to main.
      <img src="docs/screenshots/en-worktree.png" alt="First-Class Worktree Workspace" />
    </td>
    <td width="50%">
      <strong>One-Click Sync Worktree with Main</strong><br />
      Smart strategy picker (Fast-Forward, Rebase with <code>--autostash</code>, or Merge), switchable upstream base, and isolated execution with automatic 3-way conflict handoff.
      <img src="docs/screenshots/en-worktree-sync.png" alt="One-Click Sync Worktree with Main" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Side-by-Side Word Diff &amp; Pure-UI Commit Tree</strong><br />
      Merged commit tree with pure-UI atomic selection, distinct <code>U</code> untracked badges, whitespace controls, split word-level syntax-highlighted diffs, and hunk staging.
      <img src="docs/screenshots/en-commit-diff.png" alt="Side-by-Side Word Diff and Pure-UI Commit Tree" />
    </td>
    <td width="50%">
      <strong>Fullscreen Full-File Diff Viewer</strong><br />
      Expand any diff into a distraction-free full-file comparison with preserved per-hunk stage/revert controls, whitespace toggles, file stepping, and a draggable overview scrollbar.
      <img src="docs/screenshots/en-fullscreen-diff.png" alt="Fullscreen Full-File Diff Viewer" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Unified Stash &amp; Independent Shelf</strong><br />
      Switch effortlessly between Stash and Shelf under one tab; inspect Staged, Unstaged, and Untracked layers with side-by-side diffs before Apply, Pop, or Restore.
      <img src="docs/screenshots/en-stash.png" alt="Unified Stash and Independent Shelf" />
    </td>
    <td width="50%">
      <strong>Lock-Free Code Typography &amp; Diff Settings</strong><br />
      Tune monospace font family, code font size, line height, tab width, and Diff/Editor defaults with a live realistic Diff preview that updates every code view immediately.
      <img src="docs/screenshots/en-code-settings.png" alt="Code Typography and Diff Settings" />
    </td>
  </tr>
</table>

---

## Performance

**Performance and zero-jank responsiveness are GitHalo's #1 engineering rule.** All Git subprocesses, file I/O, and syntax highlighting run off the UI thread; long commit graphs, 10,000-file change trees, and massive diffs use viewport virtualization (`uniform_list`) plus precomputed diff-block and ruler indices — never per-frame full scans.

### Measured Samples (macOS Apple Silicon)

- **Compact Installer & Native Binary**: **6.6 MiB** compressed `.dmg` installer (**15 MiB** self-contained Mach-O arm64 executable) — no Electron bundle, no JVM runtime.
- **Instant Large Multi-Hunk Diff (Zero Main-Thread Freeze)**: Where many desktop Git clients stall or lock up on huge diffs, GitHalo opens a real-world **17,500+ line / 30-hunk** heavily modified JavaScript file **instantly** (viewport-virtualized code + word-level diff on frame 1) and completes full background `syntect` syntax highlighting in **~52 ms** — backed by separate left/right parse streams, per-hunk state resets, and parser circuit breakers for minified/complex files.
- **Multi-Commit Aggregated Diff (~100× Faster Batching)**: Selecting **30+ cross-branch commits** aggregates all changed files and diffs via single-process `git log --stdin` + `git diff-tree --stdin` pipelines in **~15 ms** (down from ~1.6 s across 90+ per-commit subprocesses), with instant stale-request skipping during rapid selection.
- **Antialiased Commit Graph Curves (~11× Faster Rendering)**: Device-pixel-aligned dual-cubic Bezier branch junctions are rasterized off the UI thread and cached by geometry/color — reducing median CPU paint time across common lane spans from **318.6 µs to 28.0 µs**.
- **Native Window (Debug build)**: First interactive frame in **232–402 ms**, steady-state RSS **68.7–69.4 MiB** (with loaded worktrees).
- **8-Repository Grouped Workspace (Release data-layer benchmark, warm cache, 3-round median)**:
  - Reopen persisted SQLite registry & groups: **3.1 ms**
  - Expand group to all 8 local `↓ / ↑` counts ready: **463.7 ms**
  - Switch repository to first parsed text Diff: **184.0 ms**
  - Concurrent local bare-remote Fetch across all 8 repos: **860.2 ms**

> Measured on Apple Silicon macOS with Git 2.50.1 and the built-in offline Git test fixture (`client/src/git/fixtures/sync.bundle`).

Reproduce the benchmark locally:

```bash
cd client
cargo test --release --locked --no-default-features --test integration first_release_timings -- --ignored --nocapture
```

---

## Keyboard Shortcuts

| Shortcut (macOS / Linux & Win) | Action |
| --- | --- |
| `Cmd+Shift+P` / `Ctrl+Shift+P` | Find an action in the **···** menu |
| `Cmd+O` / `Ctrl+O` | Add a local repository |
| `Cmd+K` / `Ctrl+K` | Open Commit panel |
| `Cmd+Shift+K` / `Ctrl+Shift+K` | Open Push confirmation |
| `Cmd+T` / `Ctrl+T` | Open Pull dialog |
| `Cmd+L` / `Ctrl+L` | Focus Commit Log search & filter |
| `Cmd+B` / `Ctrl+B` | Toggle standalone Branches column in Log |
| `Cmd+\` / `Ctrl+\` | Show / hide sidebar |
| `Cmd+1`–`Cmd+5` / `Ctrl+1`–`Ctrl+5` | Switch between Repos, Project Files, Commit, Worktree, and Stash (with Shelf) |
| `Cmd+=` / `Cmd+-` / `Cmd+0` · `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom UI scale (`90%`–`130%`) / reset to `100%` |
| `Option+Cmd+=` / `-` / `0` · `Ctrl+Alt+=` / `-` / `0` | Adjust code & Diff font size (`10–22px`) / reset |
| `←` / `→` | Navigate previous / next file in full-width Commit Diff tab |

---

## Installation & Quick Start

### Prerequisites

- **Git 2.43+** (requires `git fetch --porcelain`, `git show-ref --exists`, and `git merge-file --object-id`)
- **Rust** (stable toolchain with Rust 2024 edition support)
- **macOS**: Xcode Command Line Tools (uses system fonts and runtime-compiled Metal shaders)

### Download Prebuilt Release (macOS)

Download the `.dmg` matching your Mac from the **[GitHub Releases](https://github.com/chobitsX/githalo/releases/latest)** page and drag **GitHalo.app** into `/Applications`:

- **Apple Silicon (M1 / M2 / M3 / M4+)**: `GitHalo-<version>-macos-arm64.dmg`
- **Intel Mac (x86_64)**: `GitHalo-<version>-macos-x86_64.dmg`

In-app updates (**Check for Updates**) automatically match and verify the DMG for your Mac's architecture.

> **Signed & Apple-Notarized:** Official macOS release builds (starting from `v0.6.0` for Apple Silicon, and subsequent dual-arch releases for Intel x64) are signed with an Apple Developer ID certificate (Hardened Runtime), notarized by Apple, and stapled for offline Gatekeeper verification — drag to `/Applications` and open directly with no quarantine warnings.

### Windows x64 & WSL2

Download the **Windows x86_64 ZIP** from [GitHub Releases](https://github.com/chobitsX/githalo/releases/latest), extract it to its own folder and open **GitHalo.exe**. Keep the files together. Git for Windows must be on PATH. Use **Ctrl+O** to open a repository and **Ctrl+Shift+P** for more actions. The workspace is stored in `%LOCALAPPDATA%\githalo`.

**Native WSL2 Repositories:** Add repositories located under `\\wsl.localhost\<distro>\...` or `\\wsl$\<distro>\...` directly from the folder picker or drag-and-drop. GitHalo automatically routes Git execution to Linux `git` inside that WSL2 distribution via windowless `wsl.exe --exec` (avoiding slow cross-9P Windows `git.exe` calls), opens WSL terminals in the Linux directory, and supports per-repo Linux Git binary overrides in Settings.

To update, choose **Check for Updates**, then **Download Update**. After GitHalo verifies the ZIP against the published SHA-256, choose **Open Update Package**, extract it to a new folder and launch the new **GitHalo.exe**. Your repositories and preferences carry over.

Git for Windows can track files with long paths. Some installations cannot use a repository root longer than 260 characters. If Git reports this limit during clone or init, choose a shorter root such as `D:\repos`.

To build a portable ZIP locally, run `.\client\windows\package.ps1` in an x64 Visual Studio Developer PowerShell with Rust, the C++ desktop tools and a Windows SDK installed. The script writes the ZIP and its SHA-256 file to the Cargo target directory under `packages`.

### Build & Run from Source

```bash
git clone https://github.com/chobitsX/githalo.git
cd githalo

# Build and launch the optimized release binary
cargo run --release --manifest-path client/Cargo.toml --locked
```

Useful runtime environment variables:

```bash
# Override UI language ("en" or "zh")
GITHALO_LANG=en ./client/target/release/githalo

# Override appearance theme ("light" or "dark"; defaults to OS appearance)
GITHALO_THEME=light ./client/target/release/githalo

# Point to an isolated SQLite workspace database
GITHALO_DB=/tmp/githalo-demo.sqlite3 ./client/target/release/githalo
```

Workspace registrations, group memberships, and fetch history are stored locally in:
- **macOS**: `~/Library/Application Support/githalo/workspace.sqlite3`
- **Windows**: `%LOCALAPPDATA%\githalo\workspace.sqlite3`
- UI preferences live alongside it in `preferences.ini`.

---

## Platform Support & Roadmap

| Platform | Status | Notes |
| --- | --- | --- |
| **macOS (Apple Silicon)** | Verified | Full desktop & 330+ test regression suite verified on Apple Silicon |
| **macOS (Intel x64)** | Prebuilt DMG | Dedicated signed & notarized `macos-x86_64.dmg` built via GPUI Metal backend |
| **Linux (Wayland / X11)** | Experimental | Headless core verified in CI; `gpui_platform` Wayland/X11 enabled — PRs welcome |
| **Windows (x64 & WSL2)** | Tested on Windows 11 | Native GPUI desktop client with WSL2 `wsl.exe` auto-routing and portable ZIP on GitHub Releases |

**Upcoming Focus Areas:**
- Custom themes & user-defined color schemes
- Git Submodules & Git LFS management
- Prebuilt binaries for Linux, plus Homebrew Cask distribution

---

## Contributing

Contributions are warmly welcomed! See [CONTRIBUTING.md](CONTRIBUTING.md) for architecture notes, offline test fixtures, and PR guidelines.

```bash
cd client
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

---

## Acknowledgments

- **[Zed Industries / GPUI](https://github.com/zed-industries/zed)** for the high-performance Rust GPU UI framework (`Apache-2.0`).
- **[Rebased](https://github.com/DetachHead/rebased)** (`1.1.24`) as the workflow and interaction baseline that inspired GitHalo's clean-room Rust implementation.
- **[Scap](https://github.com/zed-industries/scap)** for the public Git history used in the offline test fixture (`MIT`).

See [NOTICE](NOTICE) for full third-party attribution details.

## License

GitHalo is licensed under the [Apache License, Version 2.0](LICENSE).
