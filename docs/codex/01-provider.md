# Codex 状态栏规格

Codex 状态栏由 `statusline codex [--config <路径>]` 提供，源码在 `src/codex/` 与 `src/tokenizer/`。它是 Codex 的 stdio MCP 状态栏服务：校验 Codex 传来的状态快照，转换为与 Claude Code 相同的统一数据，用 Claude Code 侧的配置、widget 和渲染引擎生成 ANSI 行，再转换为 Codex 的 UI 树。显示内容由 ccstatusline 配置的 `codex.lines` 决定（见 README）。Codex 侧自己提供的数据只有实时速率和本轮平均速率。

快照与 UI 树的权威规格是 codex-cli 内置 create-statusline 技能中的 `statusline.d.ts` 与 `SKILL.md`（本文按 0.177.4 编写）。

## 进程结构

- 每个工作目录一个状态栏进程，没有共享服务。每个进程自己维护观察端并分词。
- o200k_base 词表在编译时由 `build.rs` 转换为紧凑表，嵌入可执行文件的只读段。多个进程共享同一份页缓存，不占私有内存，不需要释放逻辑。
- 速率按会话保留最多 12 个条目（`Session`），每项包含平均值状态（`TurnRate`）和观察端（`Observer`）。淘汰会话或关闭速率组件会结束观察端租约，线程下次唤醒时按原协议退出。
- 观察端每个连接一个线程，栈大小 256 KiB（`THREAD_STACK`，经 `spawn` 创建）。git 组使用独立的 LRU，最多保留 12 个工作目录的 Git 和 PR/MR 数据。
- 源码结构：`mod.rs` 是参数、stdio 循环、进程状态（`State`）、去重日志（`Log`）、小容量 LRU 与 `AgentState`；`mcp.rs` 是 JSON-RPC 分发和 -32602 的消息格式；`snapshot.rs` 校验快照并转换为 `StatusJson` 与 `Codex`；`status.rs` 计算速率、渲染并生成 UI 树；`config.rs` 缓存配置；`tree.rs` 把 ANSI 行转换为 UI 树；速率的数据来源只返回数据：`average.rs`（`Average`，记录格式在 `average/rollout.rs`）、`live/`（`Live`）。进程启动时调用 glibc `mallopt`：`M_ARENA_MAX=1`、`M_MMAP_THRESHOLD=65536`、`M_TRIM_THRESHOLD=131072`，避免线程 arena 和动态阈值把释放的内存留在进程里。

## 启动参数

- 只接受 `--config <路径>`。缺少路径时报 `--config 需要配置文件路径`，其他参数报用法，退出码 1。路径可以不是 UTF-8；相对路径按启动时的工作目录、按字面规范化（与 Claude Code 模式相同）。
- 没有 `--config` 时使用 `$HOME/.config/ccstatusline/settings.json`。
- 启动时先确定 CODEX_HOME（未设置时为 `$HOME/.codex`），再确定主目录（`HOME`，未设置时取 /etc/passwd）。配置和 widget 缓存（`$HOME/.cache/statusline`）都在主目录下，所以设置了 CODEX_HOME 时也校验 `HOME`。

## MCP 协议

- 逐行读取 stdin，每行一个 JSON-RPC 请求，响应写一行并立即 flush。
- 错误码：解析失败 -32700、不是对象或 method 不是字符串 -32600（id 为 null）、无 id 是通知不回复、未知方法 -32601、参数错误 -32602、意外错误 -32603（用 `catch_unwind` 捕获 panic，进程继续服务）。
- `params` 缺省为 `{}`；存在但不是对象时返回 -32602。
- -32602 的消息为 `状态栏参数无效 缺少 <路径>`、`状态栏参数无效 <路径> 类型错误`、`未知工具`、`未知资源` 或 `params 必须是对象`。快照中的路径相对快照根，数组元素写下标，如 `thread.workspace.cwd`、`account.rate_limits[0].primary_limit.used_percent`；快照本身不是对象时路径为 `state`。
- `resources/read` 的 `contents[0].text` 是 UI 树的 JSON 字符串（UTF-8 原文，对象键按字母排序）。

## 快照校验

`resources/read` 的 `params._meta["com.openai/codex-statusline-state"]` 只校验转换时读取的字段，类型按 `statusline.d.ts` 的 `StatuslineState`，按 account、app、thread 的顺序检查，第一个问题返回 -32602。Codex 收到错误响应会停掉状态栏，所以不读取的字段（`config`、`app.display_mode`、`model.provider`、`thread.approval`、`permissions` 的其他字段、`account.workspace`、`limit_name` 等）缺失或类型变化都不检查；原始快照仍完整放在 `codex` 键下。

- 必需字段缺失报 `缺少`，类型不符报 `类型错误`，路径如 `account.rate_limits[0].primary_limit.used_percent`。`key?: T` 可以缺省，存在时必须是 T（null 也是类型错误）；`key: T | null` 可以缺省或为 null。
- 数字字段只接受 JSON 数字，字符串字段只接受 JSON 字符串。`RunState` 等字符串字面量联合只校验是字符串，新版 Codex 增加的取值照常接受。

| 对象 | 必需字段 | 可选字段 |
| --- | --- | --- |
| 根 | `account`、`app`、`thread` | |
| `account` | `rate_limits`（数组） | |
| `account.rate_limits[i]` | `limit_id` | `primary_limit`、`secondary_limit`（可为 null） |
| 限额窗口 | `used_percent` | `window_minutes`、`resets_at`（可为 null） |
| `app` | `cli_version` | |
| `thread` | `id`、`agent.state`、`model`、`workspace.cwd`、`usage` | `name`（可为 null）、`permissions` |
| `thread.model` | `display_name` | `id`、`reasoning_level`、`service_tier_display_name` |
| `thread.usage` | `context` | `total`、`cost` |
| `thread.usage.context` | | `context_window_size`、`used_tokens`、`used_percentage` |
| `thread.usage.total` | `total_input_tokens`、`cache_read_input_tokens`、`cache_write_input_tokens`、`output_tokens` | |
| `thread.usage.cost` | | `total_cost_usd` |
| `thread.permissions` | `display_name` | |

## 统一数据

快照转换为 Claude stdin 结构的 JSON，经 `claude::status::parse_status` 得到 `StatusJson`。custom-command 收到的是它的规范化 JSON，原始快照原样放在顶层 `codex` 键。插件将 MCP 进程工作目录设为安装目录以定位可执行文件。custom-command 子进程单独使用 `thread.workspace.cwd`，相对路径按会话工作目录解析。

| `StatusJson` 字段 | 快照来源 |
| --- | --- |
| `session_id` | `thread.id` |
| `cwd`、`workspace.current_dir` | `thread.workspace.cwd` |
| `model` | `{id: thread.model.id, display_name: thread.model.display_name}`，没有 id 时只有 `display_name` |
| `version` | `app.cli_version` |
| `effort.level` | `thread.model.reasoning_level`，没有时不设 `effort` |
| `cost.total_cost_usd` | `thread.usage.cost.total_cost_usd`，没有时不设 `cost` |
| `context_window.context_window_size` | `thread.usage.context.context_window_size` |
| `context_window.used_percentage`、`remaining_percentage` | `thread.usage.context.used_percentage` 与 100 减去它 |
| `context_window.total_input_tokens`、`total_output_tokens` | `thread.usage.total` 的 `total_input_tokens`、`output_tokens` |
| `context_window.current_usage` | `thread.usage.context.used_tokens`（数字形式，context widget 把它当作当前上下文长度） |
| `transcript_path` | 不设：Codex rollout 不是 Claude transcript 格式 |

`StatusJson` 没有对应字段的数据放在 `context::Codex` 中，渲染时 `RenderContext.source` 为 `Source::Codex`：

| `Codex` 字段 | 来源 |
| --- | --- |
| `run_state` | `thread.agent.state` 原文 |
| `rate` | 见下节 |
| `thread_name` | `thread.name` |
| `service_tier` | `thread.model.service_tier_display_name` |
| `permissions` | `thread.permissions.display_name` |
| `tokens` | `thread.usage.total`：全部输入、缓存读、缓存写、输出。OpenAI 不报告缓存写入（为 0），`cache-hit-rate` 因此按 缓存读 ÷ 全部输入 计算 |
| `limits` | `account.rate_limits` 中所有非 null 的 `primary_limit`、`secondary_limit`，按快照顺序，带所属的 `limit_id` |

## 速率

生效的行包含 `output-speed` 时，按 `thread.id` 取会话条目，先续租观察端（`Observer::sample`），再更新平均值状态（`TurnRate::update`）。`working`、`thinking`、`waiting` 为生成中。没有该组件时不查询计时数据库、不读 rollout、不启动或续租观察端，清除已有速率状态。重新启用时按当前快照和会话记录重新取数。

| 情况 | `Codex.rate` |
| --- | --- |
| 观察端有样本 | 实时速率（`live: true`） |
| 观察端连接中断或无法启动 | `Err("实时速率不可用")` |
| 生成中没有实时样本，本轮有平均值 | 平均速率（`live: false`） |
| 生成中没有实时样本，本轮没有计入的消息、有消息缺少计时或读取会话记录出错 | `Ok(None)` |
| 不在生成，读取会话记录出错 | `Err("计时不可用")`，错误写去重日志 `读取 Codex 计时失败 <原因>` |
| 不在生成，本轮没有计入的消息 | `Ok(None)` |
| 不在生成，有消息缺少计时 | `Err("计时不可用")` |
| 不在生成，本轮平均值 | 平均速率（`live: false`） |

速率的显示格式由 `output-speed` widget 决定。

## 配置与渲染

- 配置用 `claude::settings::load_settings` 读取，再由 `Settings::into_codex` 把 `lines` 换成 `codex.lines`（没有时为内置的 Codex 默认行）。其他设置（颜色级别、powerline、分隔符、覆盖色等）两边共用。
- 配置按文件元数据缓存。设备号、inode、大小、mtime 和 ctime（纳秒）都不变时沿用上次的解析结果，读取元数据失败（包括文件不存在）时按失败原因缓存。先取元数据再读取，两者之间文件发生变化时下次读取会重新加载。配置无效时 stderr 的报错只在文件变化后出现一次。
- 每次读取：`RenderContext::new(&data, &settings, None, sys::now_ms(), paths::cache_dir())`，`source` 设为 `Source::Codex`，颜色用 `Colors::for_codex`，经 `render::render_lines` 得到 ANSI 行。Codex 不提供 footer 宽度，所以不探测终端宽度。
- `Colors::for_codex`：命名颜色（cyan、bgBlue 等）在任何颜色级别都输出 16 色序列，UI 树中 8 个标准色成为 Codex 的颜色名，跟随终端主题；亮色 Codex 没有颜色名，按 xterm 调色板换算为 `#RRGGBB`。`hex:`、`ansi256:` 与渐变仍按颜色级别输出。
- 配置无效时与 Claude Code 一样在第一行前加 `⚠ invalid config | `（`claude::with_config_badge`），然后由 `tree::ui_tree` 转换为 UI 树。
- 渲染返回 `RenderError`（如 git 意外失败）或 UI 树超出 Codex 的限制时不返回错误响应，状态栏显示 `tree::error_tree` 的红色说明，同时写去重日志 `状态栏渲染失败 <说明>`；恢复正常后再出现时重新记录。

## Git 和 PR/MR

- 按原始工作目录隔离。每次检查实际 Git 目录的身份、HEAD、index 和共享缓存的文件元数据。关联工作树的 `.git` 指针未变时复用路径。其他进程替换或删除磁盘缓存后，下次刷新重新加载。
- Git 查询沿用 `gitCacheTtlSeconds`，默认 5 秒，0 表示仅随仓库和缓存变化失效。过期重查后，结果相同只在内存中续期。写回磁盘前检查共享缓存是否仍为读入的版本，避免晚完成的查询覆盖新结果。
- 原始远程 URL 不落盘。解析结果只在内存中保留，最长 5 秒，仓库配置或工作树配置变更会使其失效。隐藏无 PR 和查询中提示时仍安排后台刷新，省去为提示文字执行的 `git remote -v`。
- 复用 PR/MR 缓存时仍按分支或 detached HEAD、30 秒有效期和 CI 字段需求判断是否刷新。同一目录和引用连续出现相同失败时只报告一次，恢复后再次失败会重新记录。

## 平均值（`TurnRate`）

- 用 `state_5.sqlite` 的 `SELECT rollout_path FROM threads WHERE id=?` 找到 rollout，用 `thread_history_1.sqlite` 中最后一轮的 `rollout_byte_offset` 定位到最后一轮。SQLite 只读打开（`SQLITE_OPEN_READ_ONLY`，busy timeout 300 ms），查询完即关闭。
- 读取 rollout 时不整行读入内存：用 `serde_json::StreamDeserializer` 从 `offset` 读到 stat 得到的 `size` 为止，逐条反序列化。记录和 `payload` 都用自定义 visitor，要求 `type` 键在 `payload` 之前出现（Codex 序列化顺序为 timestamp、ordinal、type、payload；payload 内 type 在首位），否则报格式错误。只有 `event_msg` 的 `task_started` 和 `item_completed` 读取所需字段，其余值用 `IgnoredAny` 跳过，不分配大字符串。
- 末尾不完整的记录（EOF 错误）停止读取，不前移 offset，其他解析错误按读取出错处理。读到末尾只剩空白时 offset 直接移到 `size`。
- ready 与生成中每次读取都增量读取 rollout，其他状态（如 starting）不读取。快照不带轮次 id：从非生成状态进入生成后，读到新一轮的 `task_started` 之前平均值为空，不沿用上一轮；生成状态之间切换不清空。
- 每 10 秒复查 rollout 路径，状态变化或旧文件消失时立即复查。成功读取后，路径、设备号、inode、大小、mtime 和 ctime 均未变化时直接复用结果，含未完成的尾记录。文件变化时重新打开，以描述符上的元数据和已读前缀首尾各 64 字节的指纹校验追加。路径或内容失效时清除上轮消息并从 SQLite 重新取得最近一轮偏移。
- 读取出错（格式、SQLite、IO）后暂停 10 秒再重试，期间沿用这次的错误，不重复解析同一条坏记录；状态变化时清除错误并立即重试。
- 记录字段类型不符（如 `turn_id` 不是字符串、`item` 为 null）一律按格式错误处理。
- 只计入当前会话、当前轮次的 `AgentMessage`：`content_token_count` 为 0 的消息跳过；计时缺失或结束早于开始的消息让平均值变为缺少计时；时长不足 1000 ms 的消息多为整段一次到达，不计入。消息按 item id 保持插入顺序，同一 id 以最后一次为准。

## 实时速率（`Window`、`Observer`）

- 默认行同时包含运行状态和速率。只采样 `item/agentMessage/delta`，对应消息完成时清空窗口。工具执行和推理期间没有实时样本，显示本轮已完成消息的平均值。
- 时间用进程内单调时钟的秒数（f64），所有函数接受 `now` 参数以便测试。
- `Window`：窗口 5 秒、暂停 2 秒清空、样本不足 1 秒不出速率。
- 观察端协议：以 `codex-tui` 身份和快照的 `app.cli_version` 初始化，带 `optOutNotificationMethods` 列表；先只读 `thread/read` 确认会话，再 `thread/resume` 订阅；`turn/completed` 只清窗口；租约 6 秒、RPC 超时 3 秒；resume 失败在 active 期间每 0.25 秒重试（含首次最多发送 4 次）；只有 initialize 失败是致命错误；永不回复服务端请求；日志去重。
- WebSocket 用 tungstenite 走 `UnixStream`，URL `ws://localhost/`，握手超时 2 秒，最大消息与帧 16 MiB，读缓冲 8 KiB。读超时通过 `set_read_timeout` 实现，`WouldBlock`/`TimedOut` 视为本次等待结束，tungstenite 会保留未读完的帧。退出时发送 close 并最多等 0.5 秒。
- 握手后每次写入限时 2 秒。App Server 停止读取而不断开时写入超时，按连接中断处理（`App Server 写入超时`）：速率为 `实时速率不可用`，5 秒后重建连接。读取时自动回复的 pong 写入超时由 tungstenite 留待下次，不阻塞读取。
- 资源不足无法创建观察端线程时同样为 `实时速率不可用`，记录 `无法创建观察端线程 <原因>`（去重），5 秒后重试，不影响状态栏其他内容。
- 连接不存在或被拒绝时不算错误，5 秒后重试并记录 `未连接共享 App Server`。
- 消息先按原文（`RawValue`）取出 `id`、`method`、`params`、`result`、`error`，再只解析用到的字段，不为整条消息建立 `Value`。字段类型不符按格式错误断开连接。
- 连接中断的日志只写错误类别（`IO <kind>`、`WebSocket <错误>`、`App Server RPC 超时`、`格式错误 <固定说明>`），不写服务端数据；RPC 失败写出错误码的 JSON 原文。
- 去重日志只有一种实现（`Log`）：状态栏的各类问题与每个观察端各用一份。观察端的那份放在与线程共享的状态中，跨连接沿用。
- 源码结构：`live/window.rs` 是速率窗口，`live/session.rs` 是观察端线程在一条连接上的协议状态机（订阅、重试、超时都是 `Session` 的字段，请求类型是 `Rpc`），`live/protocol.rs` 是消息与错误类型，`live/mod.rs` 管理观察端线程的启动，并把窗口分词后作为 `Live` 交给状态栏。

## 测试

- 单元测试在各模块的 `tests` 子模块中：快照的必需与可选字段、转换出的 `StatusJson` 与 `Codex`、速率的各种状态、配置缓存、参数解析。观察端协议用 `UnixStream::pair` 和 `tungstenite::accept` 的假 Daemon（`live/session/fake_daemon.rs`）回放响应，每发一条事件用 ping/pong 等客户端处理完再记录窗口。
- `tests/codex_mcp.rs` 在沙箱 HOME 中运行可执行文件：MCP 协议、参数与 CODEX_HOME、快照校验（读取的字段与不读取的字段）、默认行、`codex.lines`、`--config`、配置变化后重新读取、无效配置徽标、渲染错误、custom-command 收到的 JSON，以及平均速率与没有 Daemon 时的速率。只比较 UI 树中每行的可见文字。
- `integration_test.py` 启动 release 可执行文件（默认 `target/x86_64-unknown-linux-gnu/release/statusline`，可用 `STATUSLINE` 环境变量指定），用 `--config` 指向测试自己的配置、HOME 指向临时目录，通过状态栏输出、进程线程数和 stderr 黑盒验证观察端。真实 TUI 用例在 tmux 中运行 Codex，配置在 TUI 运行中改写，用 `capture-pane -e` 检查文字与颜色：默认行、`codex.lines` 中的实时速率与平均值、带端帽和背景色的 powerline（每段背景色与分隔符颜色）、flex-separator 把右侧内容推到行尾、多行、配置错误徽标。状态栏客户端 `scripts/codex_client.py` 与 `scripts/measure_memory.py` 共用，每个请求限时 10 秒，超时即失败；PATH 中没有 codex 时跳过整个模块。观察端是否已完成 initialize 由观察端 socket 的读超时判断（用 `pidfd_getfd` 复制状态栏进程的 socket 读取 `SO_RCVTIMEO`，大于 RPC 超时即为稳定等待），需要 Linux 5.6 以上并允许父进程 ptrace 子进程。模拟模型每个测试重新开始。

## 分词器

只实现 `encode_ordinary` 的计数，结果必须与 tiktoken 0.12.0 的 o200k_base 完全一致。

词表表格（`build.rs` 生成，`include_bytes!` 嵌入）：

- 校验 `encodings/fb374d419588a4632f3f557e76b4b70aebbca790` 的 SHA-256 为 `446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d`，rank 必须是 0..N 连续。
- 按 token 字节序排序后生成三段：拼接的 token 字节、每项起始偏移（u32 LE，N+1 项）、每项 rank（u32 LE）。查找用二分。

预分词手写实现，语义等同 tiktoken 的 o200k 正则在 fancy-regex 下的最左优先回溯匹配：

```
[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]*[\p{Ll}\p{Lm}\p{Lo}\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?
|[^\r\n\p{L}\p{N}]?[\p{Lu}\p{Lt}\p{Lm}\p{Lo}\p{M}]+[\p{Ll}\p{Lm}\p{Lo}\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?
|\p{N}{1,3}
| ?[^\s\p{L}\p{N}]+[\r\n/]*
|\s*[\r\n]+
|\s+(?!\S)
|\s+
```

- 每个位置按顺序尝试七个分支，取第一个成功的分支，分支内部按贪婪优先回溯。前缀可选字符先尝试"取"，失败再尝试"不取"。第一分支中 `U*` 从最长往短回退，直到其后 `W+` 至少匹配一个字符。
- `\s+(?!\S)`：最长空白串到达文本末尾时整段匹配，否则长度至少 2 时少取最后一个字符，长度 1 时失败。
- `\s*[\r\n]+`：在开头的最长空白串内找最后一个 `\r` 或 `\n`，匹配到它为止；没有则失败。
- 缩写不区分大小写，按 Unicode 简单大小写折叠，`'ſ`（U+017F）也匹配 `'s`。撇号只认 ASCII `'`。
- `\s` 是 Unicode White_Space，即 `char::is_whitespace`。通用类别用 `unicode-general-category` crate，Unicode 版本须与 tiktoken 构建时的 regex-syntax 一致，用逐码点对照测试确认。

BPE 整段命中词表时直接计 1。其他片段按 tiktoken 的规则反复合并 rank 最小且最左的一对。超过 128 字节的片段使用双向链表和最小堆，每次只更新相邻候选，时间复杂度为 O(n log n)。

对照测试：`scripts/tokenizer_fixture.py` 用 tiktoken 生成用例（定向用例、固定种子随机串、所有码点分块的 token 序列哈希），Rust 单元测试读取并逐项比较 token id。

## 构建

- 发布构建：`opt-level=3`、`lto=true`、`codegen-units=1`、`strip=true`、静态链接 glibc 且不生成 PIE（`-C target-feature=+crt-static -C relocation-model=static`），通过 `.cargo/config.toml` 的 `[build] target` 只作用于目标产物。实测空进程常驻 1.2 MB、私有 76 KB；动态链接为 2.0 MB、私有约 150–220 KB。
- 静态 glibc 下不要调用 `getpwuid` 等 NSS 函数：主目录取 `HOME`，未设置时直接解析 /etc/passwd；`HOME` 为空或不是绝对路径时报错退出（`sys::home_dir`）。设置了 `CODEX_HOME` 时按同样规则校验，为空或不是绝对路径时报错退出。
