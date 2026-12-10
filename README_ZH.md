<p align="center">
  <img src="docs/design/githalo-logo.svg" width="120" height="120" alt="GitHalo Logo" />
</p>

<h1 align="center">GitHalo</h1>

<p align="center">
  <strong>基于 Rust + GPUI 构建的原生高性能桌面 Git 客户端</strong><br />
  将 JetBrains 级完整 Git 工作流、多仓分组实时同步看板与大文件多变动 Diff 毫秒秒开融于一体，彻底告别 JVM 与 Electron 的资源开销与卡顿。
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024%20Edition-orange?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/UI-GPUI%20(GPU%20加速)-2ea043" alt="GPUI" />
  <img src="https://img.shields.io/badge/License-Apache--2.0-blue" alt="Apache-2.0 License" />
  <img src="https://img.shields.io/badge/macOS-Apple%20Silicon%20%26%20Intel-1f6feb?logo=apple" alt="macOS Apple Silicon & Intel" />
  <img src="https://img.shields.io/badge/Windows-x64%20%26%20WSL2-0078d4?logo=windows" alt="Windows x64 & WSL2" />
  <img src="https://img.shields.io/badge/Tests-330%2B%20项测试通过-brightgreen" alt="330+ Tests Passing" />
</p>

---

<p align="center">
  <img src="docs/screenshots/zh-dashboard.png" alt="GitHalo 多仓业务分组总览、嵌套子仓库树与抗锯齿提交图谱" width="100%" />
</p>

## 为什么做 GitHalo？

现代研发很少只守着单个仓库——微服务拆分、前后端联调、公共组件库，再加上多个并行开发的 `git worktree`，挑一款趁手的桌面 Git 工具常常要面临尴尬的取舍：

- **JVM / Electron 客户端**：功能丰富，但动辄占用数百 MiB 到数 GiB 内存，冷启动慢，多仓切换掉帧，遇到万行级大文件多变动 Diff 时更是容易直接卡顿甚至假死。
- **轻量开源 GUI**：轻便易用，但在真正需要交互式 Rebase、内置三方冲突编辑器、按变更块局部提交或独立 Shelf 搁置时力不从心。
- **高性能原生客户端**：体验顺滑，但大多闭源且需要付费订阅。

**GitHalo** 希望给出一个干净的解法：以 **Rust + GPUI**（[Zed](https://github.com/zed-industries/zed) 同源 GPU 渲染引擎）从零原生编写、完全开源免费，把**多仓业务分组同步驾驶舱**、**完整专业级 Git 工作流**与 **100% 本机 Git CLI 兼容性**合而为一。

### 核心能力一览

| 维度 | GitHalo | Rebased / IntelliJ Git | GitKraken | Fork / Sublime Merge | GitHub Desktop |
| --- | :---: | :---: | :---: | :---: | :---: |
| **开源免费** | Apache-2.0 | Apache-2.0 | 闭源付费 | 闭源付费 | MIT |
| **底层引擎** | **Rust + GPUI (GPU 加速)** | JVM | Electron | 原生 / C++ | Electron |
| **多仓业务分组与实时同步看板 (`↓ / ↑`)** | **原生内置** | 单项目视角 | 仅收藏夹 | 仅标签页 | 单仓切换 |
| **异步嵌套子仓库发现 & 可折叠子树** | **原生内置** | 仅平铺检测 | 不支持 | 不支持 | 不支持 |
| **拖拽文件夹入组 & 容器目录批量建组** | **原生内置** | 手动添加 | 基础拖拽 | 基础拖拽 | 基础拖拽 |
| **Git Worktrees 一等管理** | **完整支持（独立面板 + 一键同步主工作树）** | 完整支持 | 有限支持 | 有限支持 | 不支持 |
| **按块暂存与局部提交 (Hunk Commit)** | **完整支持** | 完整支持 | 付费版 | 完整支持 | 按行暂存 |
| **交互式 Rebase & 内置三方解冲突** | **完整支持** | 完整支持 | 付费版 | 完整支持 | 不支持 |
| **独立 Shelf 补丁搁置（不污染 Stash）** | **完整支持** | 完整支持 | 不支持 | 不支持 | 不支持 |
| **大文件多变动 & 全屏全文件 Diff** | **毫秒级秒开（~52 ms）+ 全屏模式** | 完整支持 | 易卡顿 | 较快 | 基础对比 |
| **多选提交净变更聚合 & 批量操作** | **完整支持（批量管线）** | 完整支持 | 有限支持 | 完整支持 | 不支持 |
| **本机 Git 兼容 & 分仓库 Git 版本** | **100% 原生 + 分仓独立配置** | 原生 | libgit2 | 原生 | 原生 |
| **Windows WSL2 仓库原生直连路由** | **原生内置（`wsl.exe` 零 I/O 自动路由）** | 部分支持 | 较慢/受限 | 受限 | 受限 |
| **双平台原生桌面支持** | **macOS (Apple Silicon & Intel) & Windows x64 + WSL2** | JVM | Electron | 原生 / C++ | Electron |
| **原生中 / 英双语** | **自动跟随系统** | 需插件 | 仅英文 | 仅英文 | 仅英文 |

---

## 核心亮点

### 1. 多仓业务分组总览、异步嵌套子仓库 & Git Worktree 一等公民
- **按业务自定义分组 & 丝滑拖拽**：将本地仓库归入不同业务组（同一仓库可跨多组并共享实时状态）。支持直接从访达（Finder）/ 文件资源管理器拖入单个或多个文件夹到指定分组（亮起高亮落点并自动展开）或空白处，也支持应用内直接拖动仓库行跨组移动；折叠分组时组头依然清晰汇总待同步数量。
- **异步嵌套子仓库自动发现 & 可折叠子树**：添加包含大量嵌套微服务子仓的父项目时，主仓库零等待即刻可用，后台低优先级剪枝扫描线程（跳过 `node_modules`/`target`/符号链接、命中 `.git` 即止）在毫秒级发现全部子仓库并以轻提示引导纳管。可一键勾选**挂在父仓库下形成可折叠子树**（支持**双击父仓整行**或点击子仓胶囊直接展开/收起，右键支持「刷新主仓及全部子仓库」）或新建独立分组；每个子仓库均享有 100% 与主仓库平权的完整 Git 能力。
- **普通容器文件夹智能批量建组导入**：直接把本身不是 Git 仓库、但内部装着多个 Git 项目的普通目录拖入列表，自动后台扫描并弹窗一键按目录名建组批量导入。
- **零噪音实时同步状态、快速筛选与侧栏自适应计数**：侧栏顶部内置 **`全部 / 有改动 / 待同步`** 三段即时筛选条，仅在存在变动或待同步提交时展示紧凑彩色本地改动数、`↓ 落后 / ↑ 领先` 胶囊与 `{n} wt` 关联工作树徽章（彻底消除 `0 / 0` 噪音）；顶部四段式页签（`仓库 / Commit / Worktree / Stash`，其中 `Stash` 内置 `Stash | Shelf` 分段切换）采用 5 阶自适应圆点/胶囊计数，在各种侧栏宽度下均清晰不省略，并支持切回窗口时的 Stale-While-Revalidate 无感静默刷新。
- **并发可控、故障隔离的后台 Fetch & 静默定时自动 Fetch**：支持单仓刷新、父仓及全部子仓联动刷新、整组一键刷新，自动合并重复请求并限制并发；同时支持**可配置间隔与作用域的静默定时自动 Fetch**（内置失败退避策略），零打扰保持 `↓ / ↑` 状态常新。某个仓库断网、HTTP 401、路径失效或 WSL 发行版已停止时，绝不影响其他健康仓库继续刷新，并支持逐行单独重试。
- **严格的异步状态归属校验**：每个后台读写任务均绑定发起时的工作树、分支与上游快照。刷新期间切仓或在终端切分支，迟到结果绝不会串仓或污染当前草稿与刷新时间。
- **一级 Worktree 工作区与一键同步主工作树**：独立一级 **`Worktree`** 面板（`⌘4` / `Ctrl+4`）专为多分支并行开发与 AI Coding Agent 工作树场景打造——点击即可**无感切入**任意关联 worktree（完整接管 Log / Commit / Diff / 分支抽屉而**不污染主仓库树**），顶栏展示 `WT · <name>` 身份胶囊与一键回主仓按钮，失效路径可自动清理自愈；异步汇总每棵 worktree 的本地改动数与相对主工作树的 `↓ / ↑` 提交差，点击 `↓` 徽标或操作菜单即可触发 **「同步主工作树」**（智能推荐 Fast-Forward / Rebase `--autostash` / Merge 策略、支持在主仓领先远端时切换同步基准、全流程严格隔离在目标 worktree 内执行，遇到冲突自动跳入 Commit 三方解冲突闭环）。

### 2. 完整的专业级 Git 工作流
- **双模式变更树与精准局部提交**：默认**合并视图**采用**纯 UI 复选框原子提交**——用醒目橙色 `U` 徽标区分未跟踪文件、勾选不提前污染 Git Index 且文件列表绝不跳动瞬移；同时支持一键切换经典「已暂存 / 未暂存」双区视图（三态复选框直连 Git Index，局部 Hunk 自动呈现半选态 `−`）。内置 7 键专业工具栏、右键一键添加 `.gitignore` / 回滚 / 搁置 / 编辑器打开、可拖拽提交框高度、提交历史消息下拉、`⌘Enter` / `Ctrl+Enter` 直接提交以及「更多」菜单（审阅确认、`-s` Signed-off-by、`--no-verify`、Conventional 前缀）。
- **双模式分支与标签树（侧栏底部分支抽屉 + `⌘B` 独立分栏）**：按 `HEAD / Local / Remote / Tags` 分组展示（默认开启 Tags 显示）并支持 `/` 目录折叠、星标收藏置顶、实时搜索、点击筛选 Log 或跳转定位；默认在**侧栏底部以可拖拽高度抽屉**呈现（保持清爽三栏黄金比例），按 `⌘B` 即可一键展开为 **Log 左侧独立分栏**，内置完整右键菜单（远端分支检出、Checkout & Rebase、修订对比、与工作树 Diff、`F2` 重命名及安全删除）。
- **切换仓库与更多操作**：点左上角仓库名可按名称、路径或当前分支搜索全部已登记工作树，最近使用的仓库优先显示。点右上角 **···** 或按 `⇧⌘P` 可查找 Git 操作与应用设置。
- **可视化交互式 Rebase 与中断恢复**：支持标准 Rebase（含 `--autostash`）与可视化交互式 Rebase（上下调序、切换 `Pick / Reword / Squash / Fixup / Drop` 与自定义提交说明）；冲突中断后展示进度横幅，重启应用后仍可无缝 `Continue / Skip / Abort`。
- **内置三方冲突解决器**：按操作语义（Merge / Rebase / Cherry-pick / Revert）清晰标注 `Base / Yours / Theirs`，支持一键采用本地、采用传入、保留双方，或使用内置多行合并编辑器手动编辑后直接保存暂存。
- **Merge、Cherry-pick、Reset 与 Revert**：合并支持快进 / `--no-ff` / `--ff-only` / `--squash`；Cherry-pick 支持 `-x` 与合并提交 `-m`；支持 Undo Commit（`--soft HEAD^`）、Reset（`Soft / Mixed / Hard / Keep`）与 Revert（含冲突恢复）。
- **一体双仓搁置体系：Stash 与独立 Shelf** *（统一整合于 `Stash` 页签顶部的 `Stash | Shelf` 分段开关）*：
  - **Stash**：按已暂存、未暂存、未跟踪三层分别预览逐文件 Diff，支持 Apply、Pop、单条 Drop 以及从原基点恢复到新分支。
  - **Shelf**：独立补丁存储于 `<git-common-dir>/githalo-shelf/`，完全不触碰 `refs/stash`；支持按文件选择性搁置、Diff 预览、Unshelve（保留或移出）及删除。
- **远端、分支、标签与默认本地克隆目录**：支持 Clone（可配置**默认本地仓库目录**，粘贴 HTTPS/SSH 克隆地址自动推断仓库名并拼接目标路径）、Init、Remotes 管理、分支上游跟踪绑定/解除（支持从侧栏底栏一键绑定）、轻量与附注标签的创建/推送/删除；Pull 支持三段策略切换（`--ff-only` / `Merge` / `Rebase --autostash`）；Push 支持 `--force-with-lease` 安全强推与日志右键「推送至此提交」。
- **全局与分仓库独立 Git 版本配置 & PATH 自动兜底**：支持在偏好设置中配置全局默认 Git，或按仓库/父目录指定独立 Git 可执行文件（纯内存零 I/O 最长前缀路由、**父仓库配置自动继承给全部嵌套子仓库**、后台异步探测版本号）；在 macOS / Unix 图形界面启动时自动补齐常用工具目录到 `PATH`，开箱兼容 Homebrew Git 与 `git-lfs`。

### 3. 万行级大文件 Diff 秒开、全屏全文件对比、代码排版引擎与内置编辑器
- **万行级大文件 Diff 毫秒秒开（零主线程卡顿）**：提交 Diff、工作区 Diff、Stash Diff 与 Shelf Diff 全部采用可见区虚拟化渲染，点击文件**即刻呈现 Diff 正文与词级行内差异**，随后由后台线程池无感异步贴上 `syntect` TextMate 语法高亮（自动丢弃过期任务）。针对超大改动与压缩文件，内置新旧流分离、按 Hunk 重置解析状态及嵌套深度/耗时熔断保护，哪怕面对 **17,000+ 行 / 30 Hunks** 的巨型改动文件也能毫秒级流畅展开，绝不卡死。
- **全屏全文件 Diff、空白符控制与丝滑交互**：采用清透三色语义（修改冰蓝 / 新增薄荷绿 / 删除柔玫瑰），配备中间双行号、GPUI 矢量三次贝塞尔连接带、右侧**可拖拽差异缩略标尺**、左右同步横向滚动、**自由文本划词复制**以及 `↑ / ↓` 上下差异快速跳转。支持一键切入**全屏完整文件 Diff 阅读器**（完整保留按块暂存/取消暂存/回滚动作、文件翻页与返回保护），全链路贯通 `--ignore-all-space` 忽略空白差异（开启时自动护栏禁用局部 Hunk 误操作），并通过纯 Canvas 覆盖层可视化空格/Tab/行尾空白，保证划词复制 100% 纯净无污染。
- **无锁全局代码排版引擎（「代码与差异」专属设置页）**：独立「代码与差异」设置面板内置**实时拟真 Diff 预览**，支持自由选择本机等宽字体、代码字号（`10–22px`，支持 `⌥⌘= / - / 0` 或 `Ctrl+Alt+= / - / 0` 随时缩放）、行距密度（紧凑 `1.45×` / 标准 `1.60×` / 舒展 `1.75×`）、Tab 缩进宽度及 Diff/编辑器默认开关，全视图即时生效且自动持久化。
- **灵活的提交详情布局（右侧 / 底部宽屏停靠）**：提交详情面板支持在日志顶栏一键切换「右侧停靠」或「日志下方宽屏分栏」，分隔线高度自动持久化，宽屏与窄屏场景同样顺手。
- **多选提交净变更聚合与批量操作**：在提交日志中支持 `Shift + 点击`、`⌘/Ctrl + 点击`、`Shift + ↑/↓`、`⌘A` 多选任意提交——连续区间一步直出抵消中间改动的净变更，非连续跨分支提交通过单进程批量 `git --stdin` 管线毫秒级聚合变更文件与 Diff；一键批量 Cherry-pick、Revert、修订对比与复制，并异步展示单提交所属分支与标签胶囊。
- **原生一体化代码编辑器与行号槽 Git 集成**：项目文件树配备 30+ 种彩色矢量文件图标与实时筛选，双击文件直接打开内置专业 GPUI 编辑器，支持 50+ 门语言（含 HTML 内嵌 CSS/JS）后台防抖异步高亮、撤销/重做、智能缩进、中文 IME、查找/替换（`⌘F`/`⌥⌘F`）、跳转行（`⌘G`）、软换行、书签（`F3`）、**行内嵌入式 Git Blame 栏**以及**行号槽实时变更色条与单块 Diff 预览/可撤销回滚**。
- **设备像素对齐的抗锯齿贝塞尔提交图谱、精细时间与结构化检索**：分叉与合流采用曲率连续双段贝塞尔曲线，并在后台线程预栅格化设备像素对齐的抗锯齿图块缓存复用（常见跨度绘制提速约 11 倍，1×/2× 屏零锯齿、零跨行接缝偏移）；搭配双环 `HEAD` 节点、Conventional 前缀弱化高亮、作者彩色首字母头像与精细化时间戳（`刚刚 / N 分钟前 / 今天 HH:MM / 昨天 HH:MM`，悬停看精确秒级时间，仅在窗口激活且存在近 1 小时提交时零开销分钟级自动刷新）；支持关键词与 `author:`、`branch:`、`after:`、`before:` 组合筛选，并支持突破初始 200 条按需加载更多历史。
- **单文件历史、逐行 Blame 与任意修订比较**：在 Diff 顶部一键打开「历史 / Blame」双页签弹窗；在提交图右键可将任意提交设为比较基准，跨版本比对文件差异。

### 4. 为极致性能、安全感、Windows WSL2 与原生桌面质感而生
- **性能优先架构 & 拉取/推送实时流式进度**：所有 Git 子进程、磁盘 I/O 与语法高亮彻底远离 UI 主线程，并带代次校验自动取消过期任务；内联渲染弹出菜单彻底消除窗口焦点切换与着色器编译卡顿。Pull / Push 支持跨仓并发执行（同仓自动互斥），实时流式解析 `git --progress` 阶段与百分比，在顶栏按钮、进度横幅、侧栏仓库胶囊与状态栏同步呈现，大同步过程依然丝滑跟手。
- **Windows WSL2 仓库原生直连支持（`wsl.exe` 自动路由）**：在 Windows 上可直接添加或拖入 `\\wsl.localhost\<distro>\...` / `\\wsl$\<distro>\...` 路径下的 WSL2 仓库——GitHalo 零磁盘 I/O 自动识别并将其所有 Git 命令通过无窗口 `wsl.exe -d <distro> --exec` 直连发行版内原生 Linux `git`，彻底告别跨 9P 运行 Windows `git.exe` 的卡顿与权限/行尾异常；支持为 WSL2 仓库单独配置 Linux Git 路径、终端直达发行版内目录、侧栏悬停清晰显示 `WSL2 (<distro>)`，发行版未启动时安全报错绝不阻塞其他仓库。
- **双平台原生交互打磨、静默更新与全局自适应缩放**：内置完整 7 组 macOS 原生菜单栏、侧栏主/子仓库原生向系统外部（终端 / 访达 / 编辑器）拖拽目录、Windows x64 原生桌面适配（`Ctrl+` 快捷键体系、`%LOCALAPPDATA%\githalo` 与支持 SHA-256 校验更新的便携 ZIP）、**无打扰按小时静默检查更新**（右下角紧凑托盘图标与下载进度胶囊）、无遮挡底部状态栏悬停预览，以及持久化 `90%`–`130%` 全局界面缩放（`⌘=` / `⌘-` / `⌘0` 或 `Ctrl+=` / `Ctrl+-` / `Ctrl+0`）。
- **100% 直接驱动本机 Git CLI**：不依赖 `libgit2` 重写协议层，天然完美兼容你本机的 SSH Agent、GPG 签名、Git Hooks（`pre-commit` / `pre-push` 等）、`.gitconfig` `includeIf` 与凭据管理器。
- **显式确认与防误操作**：提交、推送（明确区分 Fork 推送目标与上游分支）、安全强推、Hard Reset、中止合并/变基等操作均带清晰确认预览，标明实际作用的工作树、分支、目标与文件范围。
- **原生中 / 英双语**：默认自动识别系统语言，也可在偏好设置中随时切换或通过 `GITHALO_LANG=en|zh` 临时指定。

---

## 界面实机预览

<table>
  <tr>
    <td width="50%">
      <strong>一等公民 Worktree 工作区与无感切入</strong><br />
      独立 Worktree 页签展示每棵工作树的本地改动与相对主仓 <code>↓ / ↑</code> 计数，点击即切入上下文（顶栏 <code>WT · &lt;name&gt;</code> 胶囊）而绝不污染主仓库树。
      <img src="docs/screenshots/zh-worktree.png" alt="一等公民 Worktree 工作区与无感切入" />
    </td>
    <td width="50%">
      <strong>一键同步主工作树与智能策略推荐</strong><br />
      自动识别落后状态并推荐 Fast-Forward / Rebase <code>--autostash</code> / Merge，支持切换远端基准，并在独立工作树内安全完成同步或自动跳入三方解冲突。
      <img src="docs/screenshots/zh-worktree-sync.png" alt="一键同步主工作树弹窗" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>合并视图纯 UI 勾选与三色并排 Diff</strong><br />
      默认合并列表视图用 <code>U</code> 徽标清晰标识未跟踪文件，勾选即选而不瞬移；右侧支持空白符控制、词级高亮与 Hunk 级精准暂存。
      <img src="docs/screenshots/zh-commit-diff.png" alt="合并视图纯 UI 勾选与三色并排 Diff" />
    </td>
    <td width="50%">
      <strong>全屏全文件 Diff 阅读与保留操作</strong><br />
      一键切入无干扰全屏完整文件对比，完整保留逐块暂存/回滚按钮、忽略空白与空白符开关、同组文件翻页及右侧可拖拽缩略标尺。
      <img src="docs/screenshots/zh-fullscreen-diff.png" alt="全屏全文件 Diff 阅读器" />
    </td>
  </tr>
  <tr>
    <td width="50%">
      <strong>Stash 与 Shelf 一体化管理及三层预览</strong><br />
      在 Stash 页签内通过 <code>Stash | Shelf</code> 开关无缝切换，分别审阅已暂存、未暂存与未跟踪三层 Diff 后再安全应用。
      <img src="docs/screenshots/zh-stash.png" alt="Stash 与 Shelf 一体化预览" />
    </td>
    <td width="50%">
      <strong>无锁「代码与差异」排版设置与实时预览</strong><br />
      自由调节本机等宽字体、代码字号、行距密度、Tab 宽度与 Diff/编辑器默认项，内置实时拟真 Diff 预览，全视图即改即生效。
      <img src="docs/screenshots/zh-code-settings.png" alt="代码与差异排版设置" />
    </td>
  </tr>
</table>

---

## 性能表现

**极致性能与零卡顿高体感是 GitHalo 的第一工程准则。** 所有 Git 子进程、磁盘 I/O 与语法高亮均在后台线程池异步执行；长提交图、10,000 文件级变更树与巨型文件 Diff 一律采用可见区虚拟化渲染（`uniform_list`）及一次性预计算的差异块/缩略标尺索引，杜绝渲染热路径的全量扫描。

### 实测样本（macOS Apple Silicon）

- **极致轻量体积**：压缩后的 macOS `.dmg` 安装包仅 **6.6 MiB**（原生 Mach-O arm64 单可执行文件 **15 MiB**），无需打包 Electron 或 JVM 运行时。
- **大文件多变动 Diff 高性能秒开（主线程 0 ms 阻塞）**：传统桌面 Git 工具在面对大文件、多 Hunk 密集改动时往往长时间转圈甚至假死；GitHalo 打开真实工程中 **17,500+ 行 / 30 个 Hunk** 的重度改动 JS 文件时，点击即刻虚拟化呈现可见区正文与词级差异，全量后台 `syntect` 语法贴色仅需 **~52 ms** 完成，配合新旧流分离、按 Hunk 重置与解析器熔断保护，超大改动或压缩代码也能丝滑滚动、绝不卡死。
- **跨分支多选提交百倍提速**：批量选中 **30+ 条跨分支提交**聚合变更文件与 Diff，底层合并为单进程 `git log --stdin` + `git diff-tree --stdin` 批量管线，耗时仅 **~15 ms**（相比逐条调用 90+ 子进程的 ~1.6 s 提速约 **100 倍**），快速连选时过时请求 0 ms 自动跳过。
- **抗锯齿贝塞尔提交图谱提速约 11 倍**：分叉与合流双段贝塞尔曲线按设备像素对齐并在后台异步预栅格化缓存复用，常见跨度的单帧 CPU 绘制中位数由 **318.6 µs 降至 28.0 µs**。
- **原生窗口（Debug 开发构建）**：首帧可交互 **232–402 ms**，稳态内存 RSS **68.7–69.4 MiB**。
- **8 仓库分组工作区（Release 数据层基准，热缓存，3 轮中位数）**：
  - 重开恢复 SQLite 登记与分组：**3.1 ms**
  - 展开组至全部 8 仓本地 `↓ / ↑` 计数就绪：**463.7 ms**
  - 切仓至首个文本 Diff 解析就绪：**184.0 ms**
  - 整组 8 仓后台并发 Fetch 完成：**860.2 ms**

> 实测环境为 Apple Silicon macOS、本机 Git 2.50.1 及内置离线测试夹具（`client/src/git/fixtures/sync.bundle`）。

可在本地一键复跑性能基准：

```bash
cd client
cargo test --release --locked --no-default-features --test integration first_release_timings -- --ignored --nocapture
```

---

## 高频快捷键

| 快捷键（macOS / Linux & Win） | 功能 |
| --- | --- |
| `Cmd+Shift+P` / `Ctrl+Shift+P` | 在 **···** 菜单中查找操作 |
| `Cmd+O` / `Ctrl+O` | 打开并添加本地仓库 |
| `Cmd+K` / `Ctrl+K` | 打开 Commit 提交页 |
| `Cmd+Shift+K` / `Ctrl+Shift+K` | 打开 Push 推送确认 |
| `Cmd+T` / `Ctrl+T` | 打开 Pull 拉取弹窗 |
| `Cmd+L` / `Ctrl+L` | 聚焦提交历史搜索与筛选栏 |
| `Cmd+B` / `Ctrl+B` | 切换 Log 左侧独立分支分栏 |
| `Cmd+\` / `Ctrl+\` | 显示 / 隐藏侧边栏 |
| `Cmd+1`–`Cmd+5` / `Ctrl+1`–`Ctrl+5` | 快速切换仓库、项目文件、Commit、Worktree 与 Stash（含 Shelf）面板 |
| `Cmd+=` / `Cmd+-` / `Cmd+0` · `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | 全局自适应缩放（`90%`–`130%`）/ 重置为 `100%` |
| `Option+Cmd+=` / `-` / `0` · `Ctrl+Alt+=` / `-` / `0` | 调整代码与 Diff 字号（`10–22px`）/ 重置默认 |
| `←` / `→` | 在全宽「提交 Diff」标签页切换上一/下一变更文件 |

---

## 安装与快速开始

### 环境要求

- **Git 2.43+**（需要 `git fetch --porcelain`、`git show-ref --exists` 及局部块提交使用的 `git merge-file --object-id`）
- **Rust**（支持 Rust 2024 edition 的 stable 工具链）
- **macOS**：Xcode Command Line Tools（使用系统字体与运行时编译的 Metal 着色器）

### 下载预编译安装包（macOS）

前往 **[GitHub Releases](https://github.com/chobitsX/githalo/releases/latest)** 下载对应本机架构的 `.dmg` 安装包，并将 **GitHalo.app** 拖入 `/Applications` 即可使用：

- **Apple Silicon（M1 / M2 / M3 / M4+）**：`GitHalo-<version>-macos-arm64.dmg`
- **Intel Mac（x86_64）**：`GitHalo-<version>-macos-x86_64.dmg`

应用内更新（**检查更新**）会自动按本机架构匹配并校验对应的 `.dmg` 与 SHA-256。

> **已签名并通过 Apple 官方公证**：自 `v0.6.0`（Apple Silicon）及后续双架构版本（含 Intel x64）起，官方发布的 macOS 安装包均已使用 Apple Developer ID 证书（Hardened Runtime）签名、通过 Apple 公证服务审核并离线装订公证票据，下载拖入 `/Applications` 后即可直接打开，无需手动解除隔离或绕过 Gatekeeper。

### Windows x64 与 WSL2

从 [GitHub Releases](https://github.com/chobitsX/githalo/releases/latest) 下载 **Windows x86_64 ZIP**，解压到单独的文件夹，保留同目录下的文件，然后双击 **GitHalo.exe**。请先安装 Git for Windows 并让终端能找到 `git`。按 **Ctrl+O** 打开仓库，按 **Ctrl+Shift+P** 查找操作。工作区保存在 `%LOCALAPPDATA%\githalo`。

**原生 WSL2 仓库支持**：可直接选择或拖入 `\\wsl.localhost\<distro>\...` / `\\wsl$\<distro>\...` 路径下的 WSL2 仓库。GitHalo 会自动通过无窗口 `wsl.exe --exec` 将 Git 命令直连路由至对应发行版内的原生 Linux `git`（避免跨 9P 调用 Windows `git.exe` 导致的性能退化与权限问题），在终端中打开也会自动进入对应 WSL 发行版目录，并支持在设置中为单个 WSL2 仓库指定自定义 Linux Git 路径。

更新时选择 **检查更新** 和 **下载更新**。GitHalo 会用发布页提供的 SHA-256 校验 ZIP。校验通过后，选择 **打开更新包**，解压到新文件夹，再启动其中的 **GitHalo.exe**。新版会读取已有的仓库列表和偏好设置。

Git 可以处理仓库内的长路径文件。部分 Windows 环境的 Git 对仓库根目录长度有限制。如果克隆或初始化时出现长根目录提示，可选择更靠近盘符的位置，例如 `D:\repos`。

从源码生成试用包时，在已安装 Rust、C++ 桌面工具及 Windows SDK 的 x64 Visual Studio 开发者 PowerShell 中运行 `.\client\windows\package.ps1`。ZIP 与 SHA-256 校验文件位于 Cargo 构建目录下的 `packages`。

### 从源码构建并运行

```bash
git clone https://github.com/chobitsX/githalo.git
cd githalo

# 构建并启动 Release 优化版本
cargo run --release --manifest-path client/Cargo.toml --locked
```

常用运行环境变量：

```bash
# 临时指定界面语言（"en" 或 "zh"）
GITHALO_LANG=en ./client/target/release/githalo

# 临时指定外观主题（"light" 或 "dark"，默认跟随系统外观）
GITHALO_THEME=light ./client/target/release/githalo

# 使用独立的 SQLite 工作区数据库（适合体验或隔离测试）
GITHALO_DB=/tmp/githalo-demo.sqlite3 ./client/target/release/githalo
```

仓库登记、分组与 Fetch 记录保存在本地数据目录：
- **macOS**：`~/Library/Application Support/githalo/workspace.sqlite3`
- **Windows**：`%LOCALAPPDATA%\githalo\workspace.sqlite3`
- 视图与语言偏好保存在同目录的 `preferences.ini`。

---

## 平台支持与路线图

| 平台 | 当前状态 | 说明 |
| --- | --- | --- |
| **macOS (Apple Silicon)** | 已实机验证 | 完整桌面交互与 330+ 项自动化回归全部通过 |
| **macOS (Intel x64)** | 预编译 DMG | 独立签名并公证的 `macos-x86_64.dmg`，复用 GPUI Metal 后端 |
| **Linux (Wayland / X11)** | 实验性支持 | 数据层已接入 CI，`gpui_platform` 已开启 Wayland/X11，欢迎 PR |
| **Windows（x64 & WSL2）** | Windows 11 实机验证 | GPUI 原生桌面客户端，内置 WSL2 `wsl.exe` 自动路由，GitHub Releases 提供便携 ZIP |

**后续规划：**
- 自定义主题与用户配色方案扩展
- Git Submodules 与 Git LFS 专项工作流
- Linux 预编译安装包与 Homebrew Cask 分发

---

## 参与贡献

非常欢迎提交 Issue 和 Pull Request！开发环境配置、架构模块说明与验证命令请参考 [CONTRIBUTING.md](CONTRIBUTING.md)。

```bash
cd client
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

---

## 致谢

- **[Zed Industries / GPUI](https://github.com/zed-industries/zed)**：提供高性能 Rust GPU 桌面渲染框架（`Apache-2.0`）。
- **[Rebased](https://github.com/DetachHead/rebased)**（`1.1.24`）：作为 Git 交互与工作流的参考基线，启发了 GitHalo 的 Rust 独立实现。
- **[Scap](https://github.com/zed-industries/scap)**：离线测试夹具所用的公开 Git 历史来源（`MIT`）。

完整第三方许可与归属声明见 [NOTICE](NOTICE)。

## 开源协议

GitHalo 基于 [Apache License 2.0](LICENSE) 协议开源。
