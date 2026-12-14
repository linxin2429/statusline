# Codex 与 Claude Code 状态栏融合

两个状态栏共用同一套配置、widget 和渲染引擎。Claude Code 侧的实现作为底层；Codex 侧只保留 MCP 协议、快照到统一数据的转换、实时速率和本轮平均速率，输出时把渲染结果转换成 Codex 的 UI 树。

开工条件：架构重构（计划 0008，分支 `refactor/architecture`）并入 `main` 之后，在新的 `main` 上开始。重构会改动 `RenderContext`、widget 注册表、`render.rs` 和 `src/codex/`，下文的文件与类型名以当前 `main`（3adb1ed）为准，开工前按重构后的代码重新核对“设计”和“工作包”两节。

集成分支 `feat/unify`（`.worktree/unify`）。工作包各用分支 `feat/u-<id>` 和 worktree `.worktree/u-<id>`，验证后合入集成分支，完整验证后并入 `main`。Codex UI 树规格摘自 codex-cli 0.177.4 内置的 create-statusline 技能，副本在 `.worktree/0009-codex-ref/`（不入库）。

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
    AD --> PF[预填共享数据：token 统计、用量限额]
    AD --> CD[Codex 专用数据：运行状态、速率、线程名、权限]
    CFG[settings.json] --> RC[RenderContext]
    SJ --> RC
    PF --> RC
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

预填共享数据（渲染前写入 `Shared` 的 OnceCell，widget 照常读取）：

- `token_metrics`：由 `thread.usage.total` 计算；没有 `total` 时为 None。
- `usage`：由 `account.rate_limits` 按 `window_minutes` 归类，300 分钟为 5 小时窗口，10080 分钟为每周窗口，`used_percent`、`resets_at` 换算到 `UsageData`。Codex 模式总是预填，保证不会去请求 Claude 的用量 API。

Codex 专用数据（`RenderContext` 新增 `source: Source`，`Source::Codex` 携带）：

| 字段 | 来源 | 使用者 |
| --- | --- | --- |
| 运行状态 | `thread.agent.state` | 新 widget `run-state` |
| 输出速率 | 生成中取观察端 5 秒窗口的实时速率，否则取本轮已完成消息的平均速率；不可用时带原因文字 | `output-speed` |
| 线程名 | `thread.name` | `session-name` |
| 权限 | `thread.permissions.display_name` | `sandbox-status` |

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

| 工作包 | 范围 | 提供给其他工作包 |
| --- | --- | --- |
| `u-tree` | ANSI 到 UI 树的转换器（新文件）；渲染引擎在 Codex 模式下为 flex-separator 输出占位字符；从 `compose_output` 拆出加徽标的函数，Claude 输出逐字节不变 | `ui_tree(lines) -> Result<Value, 超限说明>`、`error_tree(message)`、加徽标函数 |
| `u-codex` | `src/codex/` 改写：快照校验与转换、预填共享数据、Codex 专用数据、配置缓存、调用渲染与转换；删除上节列出的内容；`docs/codex/01-provider.md`、`integration_test.py`、README 的 Codex 部分 | — |
| `u-widgets` | `settings.json` 的 `codex.lines` 与 Codex 默认行；`Source` 下各 widget 的数据来源；`output-speed`、`session-name`、`sandbox-status` 读取 Codex 数据；新 widget `run-state`；全部 widget 的 Codex 支持情况核对与单元测试 | 加载 Codex 配置的函数 |

开工前由集成分支先提交三者共用的接口：`Source` 与 Codex 专用数据的类型、`RenderContext` 的新字段，以及上表“提供给其他工作包”中的函数签名（先写空实现）。三个工作包的文件互不重叠，可以并行。

## 验证标准

- `cargo fmt --check`、`cargo clippy --release --all-targets` 0 警告、`cargo test --release` 通过且测试数不减少。
- Claude Code 输出不变：`python3 scripts/compare_ccstatusline.py --offline` 无 FAIL。
- 转换器：颜色、样式、背景、链接、flex、多行、超限的单元测试；用 powerline 和渐变配置生成的树不超出 Codex 限制。
- Codex：`integration_test.py` 全部通过，包括真实 TUI。真实 TUI 中检查 Codex 默认行、带 `codex.lines` 的配置、powerline 配置和配置错误徽标的显示。
- 内存：`scripts/measure_memory.py` 测得的 Codex 每个进程私有内存和 RSS 与融合前相比，增加不超过 1 MB；Claude Code 单次渲染不变。

## widget 在 Codex 中的支持情况

由工作包 `u-widgets` 填写。

## 进度

- [x] 现状调研与设计，用户确认三项决定
- [ ] 等待架构重构（0008）并入 `main`，按重构后的代码核对本计划
- [ ] 集成分支提交共用接口
- [ ] `u-tree`、`u-codex`、`u-widgets` 并行实现并各自验证
- [ ] 合入集成分支，完整验证与内存实测
- [ ] 并入 `main` 并重新构建 release

## 风险

- ccstatusline-zh 的配置界面保存时会丢弃它不认识的键，用它编辑配置会删掉 `codex.lines`。只能直接编辑 JSON，README 中说明。
- Codex 进程常驻并每秒渲染：git widget 依赖磁盘缓存与 `gitCacheTtlSeconds`，git-review 刷新会从 Codex 进程启动后台子进程。需要确认这两点在常驻进程中不会累积内存或子进程。
- 嵌套 `row` 的背景色在真实 TUI 中的效果只能实测确认。如果显示不符合预期，先报告，再决定处理方式。
