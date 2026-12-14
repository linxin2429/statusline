# Rust 状态栏

## 目标

用一个 Rust 可执行文件同时提供 Codex 和 Claude Code 的状态栏，内存开销是首要指标。

- Codex：替代 Python 版 `provider.py`、`live_rate.py` 和共享服务 `rate_service.py`，功能不变。
- Claude Code：用户要求“只需要可以通过配置文件控制状态栏的显示，并且提供同样甚至更多的可配置项，具体怎么实现我不在意，只要求内存开销足够小”。

## 范围

Claude Code 部分按上述要求确定：

- 显示完全由配置文件控制。配置格式沿用 `ccstatusline-zh` 2.2.25 的 `settings.json`（默认 `~/.config/ccstatusline/settings.json`，可用 `--config` 指定），这样已有配置直接可用，也可以继续用 `ccstatusline-zh` 的界面编辑。
- 可配置项不少于原版：全部 widget 及其选项、powerline、flex 模式、颜色级别、渐变、多行等，以及 `--hook` 模式。
- 验收标准是功能等价，不要求逐字节一致：显示的数据、文字、数值格式、颜色与布局一致；Unicode 宽度边缘情况、非默认 locale 的本地化细节、病态输入、颜色序列编码方式、缓存文件位置可以不同，差异登记在 `tests/ccstatusline/deviations.txt`。

不在范围内：ccstatusline 的 TUI 配置界面、更新检查、安装器、写回配置文件（旧版本配置只在内存中迁移）、updatemessage、hook 同步。

## 设计

```mermaid
flowchart LR
    C[Codex Daemon] -->|stdio MCP，每个工作目录一个| P[statusline codex]
    P -->|观察端 WebSocket| C
    CC[Claude Code] -->|每次刷新启动一次，stdin JSON| S[statusline]
    S -->|读取| CFG[ccstatusline settings.json]
```

| 模式 | 说明 |
| --- | --- |
| `statusline codex` | Codex MCP 状态栏。每个进程自己观察会话和分词，没有共享服务。规格见 `docs/codex/01-provider.md`。 |
| `statusline` | Claude Code 状态栏，兼容 ccstatusline-zh 的配置。规格见 `docs/ccstatusline/`。 |
| `statusline --hook` | 兼容 ccstatusline 的 hook 处理（记录技能调用）。 |

关键决策：

- o200k_base 词表在编译时转换后嵌入可执行文件，多个进程共享页缓存，不再需要共享服务。
- 静态链接 glibc、不生成 PIE，减少动态链接器和 libc 映射带来的常驻与私有内存。
- 启动时调用 `mallopt`：单 arena、64 KiB 以上直接 mmap、释放超过 128 KiB 的堆顶空闲内存。
- 大文件（Codex rollout、Claude transcript）流式解析，不整行读入，避免瞬时峰值；transcript 统计按文件偏移增量缓存。
- 用量 API 等 HTTPS 请求调用系统 `curl`，凭据经 stdin 传入，不在进程内链接 TLS 库。
- Claude Code 侧不复刻 V8/ICU：JSON 用 serde_json，显示宽度用 unicode-width 加简单的簇规则，时区经 glibc 读系统 tzdb。
- 终端宽度只读 /proc 与 TIOCGWINSZ，不启动 ps/stty/tput。
- 缓存放在 `$HOME/.cache/statusline/`；技能记录沿用 `$HOME/.cache/ccstatusline/skills/`，git-review 缓存沿用 `$HOME/.cache/ccstatusline/git-review/`，与原版互通。缓存目录按 0700、文件按 0600 创建；读写失败只写日志，不影响渲染；新建缓存文件时清理同目录 30 天未更新的文件。
- 主目录取 `HOME`，未设置时解析 /etc/passwd（静态 glibc 不能用 NSS）；`HOME` 为空或是相对路径时报错退出，不把配置、凭据和缓存落到项目目录。
- 观察端处理完超过 256 KiB 的消息后换新连接：tungstenite 的读缓冲按最大一帧扩容且不缩小。

### 模块

| 模块 | 职责 |
| --- | --- |
| `src/main.rs`、`src/sys.rs` | 模式分派；malloc 参数、终端、带超时的子进程等系统调用 |
| `src/codex/`、`src/tokenizer/` | Codex MCP 状态栏、平均值、观察端；o200k_base 分词 |
| `src/claude/mod.rs` | Claude Code 入口：参数、stdin、加载配置、渲染、输出封装与配置错误徽标、`--hook` |
| `status.rs`、`settings.rs` | stdin 状态 JSON 校验；配置校验、默认值、内存迁移 |
| `render.rs` | 渲染引擎（普通/powerline、flex、autoAlign、截断、跨行序号） |
| `ansi.rs`、`width.rs`、`colors.rs`、`gradient.rs`、`hyperlink.rs` | 转义序列、显示宽度、颜色、渐变、OSC 8 |
| `fmt.rs`、`time.rs`、`paths.rs`、`cache.rs`、`terminal.rs`、`skills.rs` | 数字格式、时间与时区、路径、磁盘缓存、终端宽度、技能记录 |
| `context.rs` | RenderContext、共享数据类型与惰性计算 |
| `widgets/` | 注册表与分派；`common.rs` 是各组共用的工具（JS 空白、工作目录、进度条等）；git、context、transcript、usage、misc、jj 六个组各自实现 |

## 验证标准

- 分词：与 tiktoken 0.12.0 逐 token 一致（定向用例、随机用例、全部码点）。
- Codex：Rust 单元测试覆盖原 Python 单元测试的场景；`integration_test.py` 驱动 Rust 可执行文件全部通过，包括真实 TUI。
- Claude Code：`scripts/compare_ccstatusline.py` 的全部用例 PASS 或登记为 DEVIATION（依赖当前时间或运行环境的 VOLATILE 用例人工核对），FAIL 为 0；单元测试覆盖渲染、配置与各 widget。
- 内存：与原实现对比 Codex 状态栏进程的 RSS/PSS 和 Claude Code 单次渲染的峰值 RSS。

## 进度

- [x] 现状调研，Codex 移植规格。
- [x] ccstatusline 行为规格与对照用例。
- [x] Claude Code 核心：入口、配置、渲染引擎、公共工具、`--hook`。
- [x] Claude Code 六组 widget（git、context、transcript、usage、misc、jj）。
- [x] Codex 模式，与 Claude Code 部分合并到分支 `rust-provider`；删除 Python 实现及其测试。
- [x] 验证：`cargo test --release` 212 项通过（1 项需本地 rollout 数据，默认忽略）；clippy 无警告；对照 506 个用例 PASS 473、DEVIATION 24、VOLATILE 9、FAIL 0；Codex 集成测试 9 项通过。
- [x] 第一轮评审修复：缓存读写失败降级、主目录解析、transcript 与 git 路径交给操作系统解析、韩文字母宽度、观察端大消息后换连接、git/gh 子进程读管道受同一期限约束、缓存权限、effort 与 session-name 的长行流式解析、缓存清理。修复后 `cargo test --release` 227 项通过；对照 511 个用例 PASS 476、DEVIATION 26、VOLATILE 9、FAIL 0；Codex 集成测试 9 项通过。
- [ ] 生成中的内存测量、切换 Codex 与 Claude Code 的配置、并入 `main`。

## 内存

### 原实现

Python 版 Codex 状态栏：每个工作目录一个 `provider.py` 进程，分词和观察会话由每个 `CODEX_HOME` 一个的 `rate_service.py` 共享服务运行。隔离 Daemon 中三个工作目录各一个状态栏进程、三个会话同时生成，单位 MB：

| 阶段 | 每个状态栏进程 RSS / PSS | 共享服务 RSS / PSS | 合计 RSS / PSS |
| --- | --- | --- | --- |
| 空闲 | 15.7 / 8.1 | 26.0 / 15.4 | 73.0 / 39.6 |
| 三个会话同时生成 | 15.7 / 8.1 | 79.5 / 68.4 | 126.6 / 92.6 |
| 释放分词器后 | 15.7 / 8.1 | 31.1 / 20.0 | 78.1 / 44.2 |

更早的结构没有共享服务，每个状态栏进程在首次显示实时速率后约 77 MB 并一直保留，三个目录约 231 MB。

### Rust 版

| 场景 | 结果 |
| --- | --- |
| Codex 状态栏，三个进程初始化后空闲 | 每个 RSS 2.5 MB / PSS 0.9 MB，合计 PSS 2.7 MB |
| Claude Code 单次渲染，12 个 widget（含 git、transcript、5 小时块、用量），transcript 21 MB | 峰值 RSS：无缓存 5.0 MB、有缓存 3.1 MB；原版 node 分别为 377 MB、294 MB |

| Codex 状态栏，观察端收到一条 12 MB 通知后继续显示实时速率 | RSS 3.8 MB 并保持（换连接前一直保持在 15.8 MB） |
| 单次渲染，transcript 含一条 54 MB 的候选行（thinking-effort 的工具结果行、session-name 的超长行） | 峰值 RSS 3.1 MB，与只显示模型名时的 2.8 MB 接近；整行读入时分别为 108 MB、56 MB |

空进程常驻 1.2 MB、私有 76 KB。三个会话同时生成时的内存尚未测量。

## 风险

- ccstatusline 功能多，依赖时间、网络和 git 状态的输出只能部分自动对照。
- 静态非 PIE 可执行文件没有地址随机化。输入来自本机 Codex 与 Claude Code，风险较低。
- 平均值依赖 Codex 本地 SQLite 索引和 rollout JSONL 格式，升级 Codex 后应重新运行集成测试。
