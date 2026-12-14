# Codex 状态栏移植规格

Codex 状态栏由 `statusline codex` 子命令提供，源码在 `src/codex/` 与 `src/tokenizer/`。行为等同已删除的 Python 版 `provider.py` 与 `live_rate.py`（见提交 07700bd），文中括号里的名称指 Python 版的对应函数。本文只写与 Python 版不同的地方和容易出错的细节。

## 进程结构

- 不再有共享服务。每个状态栏进程自己维护观察端并分词。`rate_service.py`、`codex_paths.py` 中的服务、锁、socket、日志全部删除。
- o200k_base 词表在编译时由 `build.rs` 转换为紧凑表，嵌入可执行文件的只读段。多个进程共享同一份页缓存，不占私有内存，不需要释放逻辑。
- 每个会话一个条目（`Session`），包含平均值状态（`TurnRate`）和观察端（`Observer`），合并为一个最多 12 项的 LRU。被淘汰的观察端线程在租约到期后自行退出。
- 观察端每个连接一个线程，gh 查询也在后台线程运行，栈大小都是 256 KiB（`THREAD_STACK`，经 `spawn` 创建）。
- 源码结构：`mod.rs` 是 stdio 循环、进程状态（`State`）、去重日志（`Log`）、小容量 LRU 与 `AgentState`；`mcp.rs` 是 JSON-RPC 分发和 -32602 的字段校验；`status.rs` 只组装状态树，每项一个函数，速率、PR 等文字格式都在这里决定；数据来源只返回数据：`git.rs`（`RepoCache` 缓存仓库信息与 PR 查询，PR 为 `PrInfo`）、`average.rs`（`Average`，记录格式在 `average/rollout.rs`）、`live/`（`Live`）；`py.rs` 是 Python 值语义（真值、int/float 运算、`str()` 与 `repr(float)`）。进程启动时调用 glibc `mallopt`：`M_ARENA_MAX=1`、`M_MMAP_THRESHOLD=65536`、`M_TRIM_THRESHOLD=131072`，避免线程 arena 和动态阈值把释放的内存留在进程里。

## MCP 协议（provider.py 的 `handle`、`dispatch`、`serve`）

- 逐行读取 stdin，每行一个 JSON-RPC 请求，响应写一行并立即 flush。
- 错误码与 Python 版一致：解析失败 -32700、不是对象或 method 不是字符串 -32600（id 为 null）、无 id 是通知不回复、未知方法 -32601、参数错误 -32602（消息以 `状态栏参数无效 ` 开头，后接缺失或类型错误的字段路径）、意外错误 -32603（用 `catch_unwind` 捕获 panic，进程继续服务）。
- `params` 缺省为 `{}`；存在但不是对象时返回 -32602。
- `resources/read` 的 `contents[0].text` 是状态树的 JSON 字符串。Python 版用 `json.dumps` 默认转义非 ASCII，Rust 版输出 UTF-8 原文，对象键按字母排序，语义相同。
- -32602 的消息为 `状态栏参数无效 缺少 <路径>`、`状态栏参数无效 <路径> 类型错误`、`未知工具`、`未知资源` 或 `params 必须是对象`，路径相对状态快照，如 `thread.workspace.cwd`。

## 状态树（provider.py 的 `statusline`）

- 照搬字段读取与 KeyError 的归属：`agent.state`、`app.cli_version` 以及平均值、实时速率相关错误归入 `计时不可用`；其余必需字段缺失返回 -32602。
- `Context {round(100 - pct)}% left`：Python `round` 是四舍六入五成双，用 `f64::round_ties_even`。
- `{x:.1f}` 用 Rust `{:.1}`，两者都对二进制精确值正确舍入，实现时用单元测试核对 `1.25`、`0.05` 等边界。
- Git 仓库信息按分钟缓存，PR 按 5 分钟缓存，均包含失败结果。仓库信息每个工作目录只占一项，分钟变化时原地重新查询。后台调用 gh 时显式传入发起查询时读取的分支名，与缓存键一致。子进程超时后 kill 并 wait。gh 输出缺少 `state`、`number` 或 `url` 时按 `PR 查询失败` 记录并缓存。
- `statusline_items` 不含 `project-name`、`git-branch`、`pull-request-number` 时不运行 git；不含后两项时不读取 HEAD。
- 渲染不等待 gh（与 Python 版不同）：每个工作目录与分支在每个 5 分钟周期发起一次后台查询（线程栈 256 KiB），渲染显示最近一次完成的结果，首次查询完成前不显示 PR。查询失败时显示 `PR 不可用`，保留到下个周期；查询成功后清除 `PR 查询失败` 的去重状态，之后再失败会重新记录。git `rev-parse`（1 秒超时，每分钟最多一次）、HEAD 读取、SQLite 查询与 rollout 增量读取都是本地操作，仍在请求中同步执行。

## 平均值（`TurnRate`）

- SQLite 只读打开（`SQLITE_OPEN_READ_ONLY`，busy timeout 300 ms），查询完即关闭。查询语句与 Python 版相同。
- 读取 rollout 时不整行读入内存：用 `serde_json::StreamDeserializer` 从 `offset` 读到 stat 得到的 `size` 为止，逐条反序列化。记录和 `payload` 都用自定义 visitor，要求 `type` 键在 `payload` 之前出现（Codex 序列化顺序为 timestamp、ordinal、type、payload；payload 内 type 在首位），否则报格式错误。只有 `event_msg` 的 `task_started` 和 `item_completed` 读取所需字段，其余值用 `IgnoredAny` 跳过，不分配大字符串。
- 末尾不完整的记录（EOF 错误）停止读取，不前移 offset，其他解析错误显示 `计时不可用`。读到末尾只剩空白时 offset 直接移到 `size`。
- ready 状态下每 10 秒复查 rollout 路径，状态变化或旧文件消失时立即复查。每次增量读取前校验文件身份、大小、变更时间和已读前缀首尾指纹。路径或内容失效时清除上轮消息并从 SQLite 重新取得最近一轮偏移。
- 读取出错（格式、SQLite、IO）后暂停 10 秒再重试，期间沿用这次的错误（显示 `计时不可用`），不重复解析同一条坏记录；状态变化时清除错误并立即重试。
- 记录字段类型不符（如 `turn_id` 不是字符串、`item` 为 null）一律按格式错误处理，显示 `计时不可用`。Python 版对其中个别情况抛出 TypeError 或 AttributeError，返回 -32602。
- `consume` 的判断顺序与 Python 版逐行相同，包括 `content_token_count` 为 0、缺失、计时缺失、时长不足 1000 ms 的分支，消息按 item id 保持插入顺序。

## 实时速率（`Window`、`Observer`）

- 时间用进程内单调时钟的秒数（f64），所有函数接受 `now` 参数以便测试。
- `Window` 的 trim、add、sample 与 Python 版相同：窗口 5 秒、暂停 2 秒清空、样本不足 1 秒不显示。
- 观察端协议与 Python 版 `Observer.listen` 逐条相同：`codex-tui` 身份与快照版本号、`optOutNotificationMethods` 列表、只读 `thread/read` 确认后再 `thread/resume`、`turn/completed` 只清窗口、租约 6 秒、RPC 超时 3 秒、resume 失败在 active 期间每 0.25 秒重试（含首次最多发送 4 次）、只有 initialize 失败是致命错误、永不回复服务端请求、`note` 去重。
- WebSocket 用 tungstenite 走 `UnixStream`，URL `ws://localhost/`，握手超时 2 秒，最大消息与帧 16 MiB，读缓冲 8 KiB。读超时通过 `set_read_timeout` 实现，`WouldBlock`/`TimedOut` 视为本次等待结束，tungstenite 会保留未读完的帧。退出时发送 close 并最多等 0.5 秒。
- 握手后每次写入限时 2 秒。App Server 停止读取而不断开时写入超时，按连接中断处理（`App Server 写入超时`）：显示 `实时速率不可用`，5 秒后重建连接。读取时自动回复的 pong 写入超时由 tungstenite 留待下次，不阻塞读取。
- 资源不足无法创建观察端线程时同样显示 `实时速率不可用`，记录 `无法创建观察端线程 <原因>`（去重），5 秒后重试，不影响状态栏其他内容。
- 连接不存在或被拒绝时不算错误，5 秒后重试并记录 `未连接共享 App Server`。
- 消息先按原文（`RawValue`）取出 `id`、`method`、`params`、`result`、`error`，再只解析用到的字段，不为整条消息建立 `Value`。字段类型不符按格式错误断开连接。
- 连接中断的日志只写错误类别（`IO <kind>`、`WebSocket <错误>`、`App Server RPC 超时`、`格式错误 <固定说明>`），不写服务端数据；initialize 失败写出错误码。
- 去重日志只有一种实现（`Log`）：状态栏的各类问题与每个观察端各用一份。观察端的那份放在与线程共享的状态中，跨连接沿用。
- 源码结构：`live/window.rs` 是速率窗口，`live/session.rs` 是观察端线程在一条连接上的协议状态机（订阅、重试、超时都是 `Session` 的字段，请求类型是 `Rpc`），`live/protocol.rs` 是消息与错误类型，`live/mod.rs` 管理观察端线程的启动，并把窗口分词后作为 `Live` 交给状态栏。

## 测试

- 单元测试在各模块的 `tests` 子模块中，覆盖 Python 单元测试的场景。观察端协议用 `UnixStream::pair` 和 `tungstenite::accept` 的假 Daemon（`live/session/fake_daemon.rs`）回放响应，每发一条事件用 ping/pong 等客户端处理完再记录窗口。
- `integration_test.py` 启动 release 可执行文件（默认 `target/x86_64-unknown-linux-gnu/release/statusline`，可用 `STATUSLINE` 环境变量指定），通过状态栏输出、进程线程数和 stderr 黑盒验证观察端。状态栏客户端 `scripts/codex_client.py` 与 `scripts/measure_memory.py` 共用，每个请求限时 10 秒，超时即失败；PATH 中没有 codex 时跳过整个模块。观察端是否已完成 initialize 由观察端 socket 的读超时判断（用 `pidfd_getfd` 复制状态栏进程的 socket 读取 `SO_RCVTIMEO`，大于 RPC 超时即为稳定等待），需要 Linux 5.6 以上并允许父进程 ptrace 子进程。模拟模型每个测试重新开始。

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
