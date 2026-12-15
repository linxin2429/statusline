# Codex 与 Claude Code 状态栏融合

两个状态栏共用同一套配置、widget 和渲染引擎。Claude Code 侧的实现作为底层；Codex 侧只保留 MCP 协议、快照到统一数据的转换、实时速率和本轮平均速率，输出时把渲染结果转换成 Codex 的 UI 树。

基于架构重构（计划 0010）完成后的 `main`（aa84e7c）。集成分支 `feat/unify`（`.worktree/unify`）。工作包各用分支 `feat/u-<id>` 和 worktree `.worktree/u-<id>`，验证后合入集成分支，完整验证后并入 `main`。Codex UI 树规格摘自 codex-cli 0.177.4 内置的 create-statusline 技能，副本在 `.worktree/0009-codex-ref/`（不入库）。

## 用户决定

| 问题 | 决定 |
| --- | --- |
| Codex 的显示由什么控制 | 与 Claude Code 共用 `~/.config/ccstatusline/settings.json`。Codex 用其中的 `codex.lines`，格式与 `lines` 相同；没有时用内置的 Codex 默认行。Codex `/statusline` 中选择的显示项（快照的 `config.statusline_items`）不再使用 |
| Codex 侧与旧 Python 版的兼容 | 放弃。删除 Python 真值、`round`、`repr(float)` 等语义，以及只为兼容存在的错误归属规则 |
| powerline 在 Codex 中的显示 | 完整支持。Codex 的 `row` 可以设 `background`，带背景色的片段放进嵌套 `row`，分隔符和端帽同样处理 |

## 设计

```mermaid
flowchart LR
    CS[Claude stdin JSON] --> SJ[StatusJson]
    XS[Codex MCP 快照] --> AD[Codex 适配] --> SJ
    AD --> CD[Source::Codex：运行状态、速率、token、限额等]
    CFG[settings.json] --> RC[RenderContext]
    SJ --> RC
    CD --> RC
    RC --> W[widget 与渲染引擎]
    W --> A1[ANSI 行]
    A1 --> T1[终端输出：Claude Code]
    A1 --> T2[UI 树转换：Codex]
```

### 统一数据

Claude stdin 的 `StatusJson` 作为统一的会话数据。Codex 适配把快照转换成 Claude stdin 结构的 JSON，再经 `parse_status` 校验得到 `StatusJson`，这样 custom-command 收到的规范化 JSON 也一致。

| `StatusJson` 字段 | Codex 快照来源 |
| --- | --- |
| `session_id` | `thread.id` |
| `cwd`、`workspace.current_dir` | `thread.workspace.cwd` |
| `model` | `{id: thread.model.id, display_name: thread.model.display_name}` |
| `version` | `app.cli_version` |
| `effort.level` | `thread.model.reasoning_level` |
| `cost.total_cost_usd` | `thread.usage.cost.total_cost_usd` |
| `context_window` | `thread.usage.context` 的 `context_window_size`、`used_percentage`（`remaining_percentage` 由它算出），`thread.usage.total` 的输入、输出 token；`current_usage` 按 context widget 的实际读取方式填写 |
| `transcript_path` | 无。Codex rollout 不是 Claude transcript 格式 |
| 顶层 `codex` | 原始快照，原样保留在规范化 JSON 中，供 custom-command 使用 |

`StatusJson` 没有对应字段的数据放在 `context::Codex` 中，`RenderContext.source` 为 `Source::Codex(&Codex)`，widget 用 `ctx.codex()` 读取。各组的数据函数在 Codex 模式下从这里取数，不读 Claude 的数据源：

| `Codex` 字段 | 快照来源 | 使用者 |
| --- | --- | --- |
| `run_state` | `thread.agent.state` | 新 widget `run-state` |
| `rate` | 生成中取观察端 5 秒窗口的实时速率，否则取本轮已完成消息的平均速率；不可用时为说明文字 | `output-speed` |
| `thread_name` | `thread.name` | `session-name` |
| `service_tier` | `thread.model.service_tier_display_name` | `model`（附在模型名后，与原 Codex 状态栏一致） |
| `permissions` | `thread.permissions.display_name` | `sandbox-status` |
| `tokens` | `thread.usage.total` | transcript 组的 token 统计（tokens-*、cache-*） |
| `limits` | `account.rate_limits` 的各窗口 | usage 组的用量数据：300 分钟为 5 小时窗口，10080 分钟为每周窗口。Codex 模式从不请求 Claude 的用量 API |

依赖 Claude 专用数据源的 widget 在 Codex 模式下不读取这些数据源、显示为空：transcript 统计（session-clock、compaction-counter、cache-timer、input/total-speed）、block-timer（扫描 Claude 项目目录）、skills（Claude hook 记录）、claude-account-email、vim-mode、voice-status、remote-control-status、terminal-width。工作包 widgets 逐个核对全部 widget，结果记入下方“widget 在 Codex 中的支持情况”。

### 配置

- `settings.json` 新增可选的 `codex` 对象，目前只有 `lines`，校验规则与 `lines` 相同。其他设置（颜色级别、powerline、分隔符、覆盖色等）两边共用。
- 内置 Codex 默认行覆盖原 Codex 状态栏的全部内容：模型与推理级别、项目名、剩余上下文、已用 token、实时与平均速率、git 分支、PR。
- Codex 进程常驻，每秒读取一次状态栏。配置文件按 inode、大小和修改时间缓存解析结果，未变化时不重新读取。
- 支持 `statusline codex --config <路径>`。

### 输出：ANSI 到 Codex UI 树

渲染引擎照常输出 ANSI 行，再由转换器生成 UI 树，渲染引擎和 widget 不需要知道输出目标。

| ANSI | UI 树 |
| --- | --- |
| 多行 | 根为 `col`（`gap: 0`），每行一个 `row`（`gap: 0`） |
| 前景色 | `text` 的 `color`：8 个标准色用颜色名，亮色、256 色、真彩色换算成 `#RRGGBB` |
| 背景色 | 放进带 `background` 的嵌套 `row`（嵌套 row 只占内容宽度） |
| 粗体、斜体、下划线 | `weight: "bold"`、`italic`、`underline` |
| dim | Codex 没有对应属性，不保留 |
| OSC 8 链接 | `link`。只接受 http(s) 绝对地址，其他协议（如 IDE 文件链接）只保留文字 |
| flex-separator | 渲染引擎在 Codex 模式下输出占位字符，转换器换成 `spacer` |
| 空格 | `text` 设 `preserveWhitespace: true` |

- 相邻且样式相同的片段合并成一个节点。
- 超出 Codex 限制（JSON 64 KiB、文字 16 KiB、256 个非空节点、深度 16）时不截断，状态栏显示红色的超限说明（含实际数量），同时写去重日志。
- Codex 不提供 footer 宽度，Codex 模式不探测终端宽度，按宽度截断和 flexMode 不生效，换行交给 Codex。
- 配置无效时与 Claude Code 一样在第一行前加 `⚠ invalid config | ` 徽标。

### Codex 侧保留与删除

保留：MCP 协议（`mcp.rs`）、去重日志、平均速率（`average.rs`）、实时速率观察端（`live/`）、分词器。平均速率与观察端改为输出数值和状态，格式统一由 `output-speed` widget 负责。

删除：`codex/git.rs` 与仓库、PR 的内存缓存（改用 git 组 widget 和 git-review 缓存）、Python 语义函数（`truthy`、`Number`、`float_repr`、`display`）、写死的显示项与颜色、`statusline_items` 的读取、PR 查询前对线程网络权限的检查。

## 工作包

集成分支已提交三者共用的接口：`context::{Source, Codex, CodexRate, CodexTokens, CodexLimit}`、`RenderContext.source` 与 `codex()`、`claude::with_config_badge`（从 `compose_output` 拆出，已实现），以及待实现的 `codex::tree::{ui_tree, error_tree}`、`Settings::into_codex`。三个工作包的文件互不重叠，并行实现。

| 工作包 | 文件 | 范围 |
| --- | --- | --- |
| `u-tree` | `src/codex/tree.rs`、`src/claude/render/`、`src/claude/ansi.rs`、`src/claude/colors.rs` | 实现 `ui_tree`、`error_tree`；渲染引擎在 Codex 模式下为 flex-separator 输出占位字符；Claude 输出逐字节不变 |
| `u-codex` | `src/codex/` 中除 `tree.rs` 外的文件、`src/main.rs`、`tests/codex_mcp.rs`、`integration_test.py`、`docs/codex/`、README 的 Codex 部分 | 快照校验与转换为 `StatusJson` 和 `Codex`；配置按文件元数据缓存；`--config`；调用渲染、加徽标、转换为 UI 树；删除上节列出的内容 |
| `u-widgets` | `src/claude/widgets/`、`src/claude/settings.rs`、`tests/claude_*.rs` | 实现 `into_codex` 与 Codex 默认行；各组数据函数在 Codex 模式下的取数；新 widget `run-state`；核对全部 widget 并填写下方支持情况 |

## 验证标准

- `cargo fmt --check`、`cargo clippy --profile fast --all-targets` 0 警告、`cargo test --profile fast` 通过且测试数不减少（基线 588 项）。工作包分支上，只由其他工作包使用的接口可以有 dead_code 警告，合入后必须为 0。
- Claude Code 输出不变：`tests/claude_*.rs` 端到端测试通过；`python3 ../golden/scripts/compare_ccstatusline.py --offline <release 产物>` 与重构时一致（PASS=480 DEVIATION=30 VOLATILE=9，无 FAIL）。
- 转换器：颜色、样式、背景、链接、flex、多行、超限的单元测试；用 powerline 和渐变配置生成的树不超出 Codex 限制。
- Codex：`integration_test.py` 全部通过，包括真实 TUI。真实 TUI 中检查 Codex 默认行、带 `codex.lines` 的配置、powerline 配置和配置错误徽标的显示。
- 内存：`scripts/measure_memory.py` 测得的 Codex 每个进程私有内存和 RSS 与融合前相比，增加不超过 1 MB；Claude Code 单次渲染不变。

## widget 在 Codex 中的支持情况

Codex 模式（`ctx.codex()` 为 `Some`）下各 widget 的数据来源。“stdin”指由快照转换成的 `StatusJson`，“codex”指 `context::Codex`。为空的 widget 不读取对应的 Claude 数据源。

git 组与 jj 组只依赖工作目录（stdin `cwd`、`workspace.current_dir`），两种模式取数相同。git-review、git-ci-status 读 git-review 磁盘缓存，过期时从 Codex 进程启动后台刷新子进程。

| widget | Codex 模式的数据来源，或为空的原因 |
| --- | --- |
| custom-text | 配置 |
| custom-symbol | 配置 |
| git-branch | git 仓库 |
| git-changes | git 仓库 |
| git-insertions | git 仓库 |
| git-deletions | git 仓库 |
| git-staged-files | git 仓库 |
| git-unstaged-files | git 仓库 |
| git-untracked-files | git 仓库 |
| git-clean-status | git 仓库 |
| git-root-dir | git 仓库 |
| git-review | git-review 缓存（gh/glab） |
| git-ci-status | git-review 缓存（gh/glab） |
| git-worktree | git 仓库 |
| git-status | git 仓库 |
| git-staged | git 仓库 |
| git-unstaged | git 仓库 |
| git-untracked | git 仓库 |
| git-ahead-behind | git 仓库 |
| git-conflicts | git 仓库 |
| git-sha | git 仓库 |
| git-origin-owner | git 远程地址 |
| git-origin-repo | git 远程地址 |
| git-origin-owner-repo | git 远程地址 |
| git-upstream-owner | git 远程地址 |
| git-upstream-repo | git 远程地址 |
| git-upstream-owner-repo | git 远程地址 |
| git-is-fork | git 远程地址 |
| worktree-mode | 为空（rawValue 为 `false`）：stdin `worktree` 是 Claude Code 的 worktree 会话，Codex 没有 |
| worktree-name | 为空：同上 |
| worktree-branch | 为空：同上 |
| worktree-original-branch | 为空：同上 |
| jj-bookmarks | jj 仓库 |
| jj-workspace | jj 仓库 |
| jj-root-dir | jj 仓库 |
| jj-changes | jj 仓库 |
| jj-insertions | jj 仓库 |
| jj-deletions | jj 仓库 |
| jj-description | jj 仓库 |
| jj-revision | jj 仓库 |
| current-working-dir | stdin `cwd` |
| model | stdin `model`，后面附上 codex `service_tier`（非空时） |
| output-style | 为空：stdin `output_style` 是 Claude Code 的输出风格，Codex 没有 |
| tokens-input | codex `tokens`：全部输入 − 缓存读 − 缓存写；没有 `tokens` 时取 stdin `context_window.total_input_tokens` |
| tokens-output | codex `tokens` 的输出；没有 `tokens` 时取 stdin `context_window.total_output_tokens` |
| tokens-cached | codex `tokens`：缓存读 + 缓存写 |
| tokens-total | codex `tokens`：全部输入 − 缓存读 + 输出，与原 Codex 状态栏的已用 token 相同 |
| cache-hit-rate | codex `tokens` 的会话累计（Codex 没有本轮数据，忽略 `cacheScopeSession`）；Codex 通常没有缓存写，命中率接近 100% |
| cache-read | codex `tokens` 的会话累计 |
| cache-write | codex `tokens` 的会话累计 |
| input-speed | 为空：速度来自 Claude transcript |
| output-speed | codex `rate`：实时速率加 `~` 前缀（`~40.0 t/s`），本轮平均速率不加；不可用时显示说明文字（不加标签）；没有速率时为空；忽略 `windowSeconds` |
| total-speed | 为空：速度来自 Claude transcript |
| context-length | stdin `context_window`；不用 transcript 中的上下文长度 |
| context-window | stdin `context_window.context_window_size`；没有时为空，不按 Claude 模型名、环境变量或 200000 默认值推断 |
| context-percentage | stdin `context_window`；不用 transcript 中的上下文长度 |
| context-percentage-usable | stdin `context_window`，需要窗口大小，没有时为空 |
| session-clock | 为空：时长来自 stdin `cost.total_duration_ms` 或 Claude transcript，Codex 都没有 |
| session-cost | stdin `cost.total_cost_usd` |
| block-timer | codex `limits` 中 5 小时窗口的重置时刻；没有时为空，不扫描 Claude 项目目录 |
| terminal-width | 为空：Codex 不提供状态栏宽度 |
| version | stdin `version`（Codex 版本） |
| custom-command | 命令照常运行，stdin 为规范化 JSON（含顶层 `codex` 原始快照） |
| link | 配置 |
| claude-session-id | stdin `session_id`（thread.id） |
| claude-account-email | 为空：数据在 `~/.claude.json` |
| sandbox-status | codex `permissions`：`SB: <名称>`，format 为 word 时 `沙箱: <名称>`，rawValue 只输出名称 |
| session-name | codex `thread_name` |
| free-memory | 系统内存 |
| session-usage | codex `limits` 中 300 分钟的窗口（快照顺序中的第一个）：`used_percent` 为用量，`resets_at` 为重置时刻。不读 Claude 凭据、不请求用量 API、不读 stdin `rate_limits` |
| weekly-usage | codex `limits` 中 10080 分钟的窗口，规则同上 |
| extra-usage-utilization | 为空：Codex 没有超额用量 |
| extra-usage-remaining | 为空：同上 |
| extra-usage-used | 为空：同上 |
| weekly-sonnet-usage | 为空：Codex 没有按模型的周限额 |
| weekly-opus-usage | 为空：同上 |
| reset-timer | codex `limits` 中 5 小时窗口的重置时刻；没有时为空（不显示“加载中”） |
| weekly-reset-timer | codex `limits` 中每周窗口的重置时刻；没有时为空 |
| context-bar | stdin `context_window`，需要窗口大小 |
| skills | 为空：数据是 Claude hook 记录 |
| thinking-effort | 只看 stdin `effort.level`，不读 transcript 和 Claude 设置；Codex 的级别不加 `?`；没有级别时为 `default` |
| vim-mode | 为空：stdin `vim` 是 Claude Code 的 vim 模式，Codex 没有 |
| voice-status | 为空：数据在 Claude 分层 settings |
| remote-control-status | 为空：数据在 Claude sessions 目录 |
| compaction-counter | 为空：压缩记录在 Claude transcript 中 |
| cache-timer | 为空：缓存状态来自 Claude transcript 尾部 |
| run-state | codex `run_state` 原文（starting、ready、working、waiting、thinking），标签 `状态: `；Claude 模式为空 |

内置 Codex 默认行（没有 `codex.lines` 时）：

| 顺序 | widget | 颜色 | 选项 | 示例 |
| --- | --- | --- | --- | --- |
| 1 | model | cyan | rawValue | `GPT-5.5 Fast` |
| 2 | thinking-effort（与 model 之间是空格分隔符） | cyan | rawValue | `high` |
| 3 | git-root-dir | blue | hideNoGit | `statusline` |
| 4 | context-percentage | green | inverse | `剩余: 75.0%` |
| 5 | tokens-total | yellow | | `合计: 25.0k` |
| 6 | run-state | brightCyan | rawValue | `working` |
| 7 | output-speed | brightCyan | rawValue | `~40.0 t/s`、`24.0 t/s` |
| 8 | git-branch | magenta | hideNoGit | `⎇ main` |
| 9 | git-review | green | hideNoGit、hideStatus、hideTitle | `PR #12`（链接） |

其余各项之间是 ` · ` 分隔符；minimalistMode 时默认行同样只输出值。

## 进度

- [x] 现状调研与设计，用户确认三项决定
- [x] 架构重构（0010）并入 `main`，按重构后的代码核对本计划
- [x] 集成分支提交共用接口
- [x] `u-tree`、`u-codex`、`u-widgets` 并行实现并各自验证
- [x] 合入集成分支。另做两处修改：Codex 模式下命名颜色保持 16 色，UI 树中成为 Codex 颜色名以跟随终端主题（`Colors::for_codex`）；后台刷新进程改为两次 fork，常驻进程不再累积僵尸进程
- [x] 完整验证：fmt、clippy 0 警告；`cargo test --profile fast` 612 项通过（单元 321，端到端 291），比基线 588 多 24 项（删除 Python 兼容、`git.rs` 与写死显示项的测试，新增转换器、快照、配置、widget Codex 模式等测试）；golden 对照 PASS=480 DEVIATION=30 VOLATILE=9 无 FAIL；`integration_test.py` 9 项通过，真实 TUI 中默认行、颜色名、powerline 嵌套 row 背景、spacer、多行、配置错误徽标显示正确
- [x] 内存实测（`scripts/measure_memory.py`）：Codex 每个状态栏进程 RSS 空闲 4.7 MB、生成中峰值 5.3 MB、130 秒后 5.4 MB，私有 0.3–0.8 MB，比 0010 的基线高约 0.2 MB；Claude Code 单次渲染冷缓存峰值 4.7 MB、热缓存 3.2–3.9 MB，与同条件下的 main 产物一致
- [ ] 并入 `main` 并重新构建 release

## 风险

- ccstatusline-zh 的配置界面保存时会丢弃它不认识的键，用它编辑配置会删掉 `codex.lines`。只能直接编辑 JSON，README 中已说明。
- Codex 进程常驻并每秒渲染：git widget 使用磁盘缓存与 `gitCacheTtlSeconds`，130 秒内常驻内存稳定；git-review 刷新的后台进程由 init 回收，不留在状态栏进程下（单元测试与隔离环境实测确认）。
- 渐变逐字符着色，每个字符约占 2 个节点，单行约 120 字符以上会超出 Codex 的 256 节点上限，状态栏显示超限说明。
- `codex::live::session::tests::lease_expiry_leaves` 依赖 0.5 秒租约，并行负载下偶尔失败（4 次完整运行中 1 次），单独运行稳定通过；本计划未改动其逻辑。
