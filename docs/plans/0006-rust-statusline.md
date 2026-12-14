# Rust 状态栏

## 目标

用一个 Rust 可执行文件同时提供 Codex 和 Claude Code 的状态栏，尽量减少内存开销。

- Codex：替代 `provider.py`、`live_rate.py` 和共享服务 `rate_service.py`，功能不变。
- Claude Code：替代 `ccstatusline-zh` 2.2.25 作为 `statusLine.command`，读取同一份 `~/.config/ccstatusline/settings.json`（支持 `--config`），支持原版全部可配置项（全部 widget 及其选项、powerline、flex 模式、颜色级别、渐变、多行等）和 `--hook` 模式。与原版功能等价：显示的数据、文字、数值格式、颜色与布局一致；Unicode 宽度边缘情况、非默认 locale 的本地化细节、病态输入、颜色序列编码方式可以不同，差异登记在 `tests/ccstatusline/deviations.txt`。内存是首要指标。

不在范围内：ccstatusline 的 TUI 配置界面、更新检查、安装器、写回配置文件（旧版本配置只在内存中迁移）、updatemessage、hook 同步。用户继续用 `ccstatusline-zh` 的界面编辑配置。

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
| `statusline` | Claude Code 状态栏，兼容 ccstatusline-zh。规格见 `docs/ccstatusline/`。 |
| `statusline --hook` | 兼容 ccstatusline 的 hook 处理。 |

关键决策：

- o200k_base 词表在编译时转换后嵌入可执行文件，多个进程共享页缓存，不再需要共享服务。
- 静态链接 glibc、不生成 PIE，减少动态链接器和 libc 映射带来的常驻与私有内存。
- 大文件（Codex rollout、Claude transcript）流式解析，不整行读入，避免瞬时峰值。
- 用量 API 等 HTTPS 请求调用系统 `curl`，凭据经 stdin 传入，不在进程内链接 TLS 库。
- Claude Code 侧不复刻 V8/ICU：JSON 用 serde_json，显示宽度用 unicode-width 加简单的簇规则，时区经 glibc 读系统 tzdb。
- 终端宽度只读 /proc 与 TIOCGWINSZ，不启动 ps/stty/tput。
- 缓存放在 `$HOME/.cache/statusline/`；技能记录沿用 `$HOME/.cache/ccstatusline/skills/`，与原版 hook 互通。

### Claude Code 模块

| 模块 | 职责 |
| --- | --- |
| `src/claude/mod.rs` | 入口：参数、stdin、加载配置、渲染、输出封装与配置错误徽标、`--hook` |
| `status.rs`、`settings.rs` | stdin 状态 JSON 校验；配置校验、默认值、内存迁移 |
| `render.rs` | 渲染引擎（普通/powerline、flex、autoAlign、截断、跨行序号） |
| `ansi.rs`、`width.rs`、`colors.rs`、`gradient.rs`、`hyperlink.rs` | 转义序列、显示宽度、颜色、渐变、OSC 8 |
| `fmt.rs`、`time.rs`、`paths.rs`、`cache.rs`、`terminal.rs`、`skills.rs` | 数字格式、时间与时区、路径、磁盘缓存、终端宽度、技能记录 |
| `context.rs` | RenderContext、共享数据类型与惰性计算 |
| `widgets/` | 注册表与分派；`basic.rs` 外的六个组文件 git、context、transcript、usage、misc、jj 各自实现 |

## 验证标准

- 分词：与 tiktoken 0.12.0 逐 token 一致（定向用例、随机用例、全部码点）。
- Codex：Rust 单元测试覆盖原 Python 单元测试的场景；`integration_test.py` 改为驱动 Rust 可执行文件后全部通过，包括真实 TUI。
- Claude Code：`scripts/compare_ccstatusline.py` 的全部用例 PASS 或登记为 DEVIATION（依赖当前时间或网络的用例除外）；单元测试覆盖渲染、配置与各 widget。
- 内存：测量多个 Codex 状态栏进程在空闲和生成中的 RSS/PSS，以及 Claude Code 单次渲染的峰值 RSS，与原实现对比。

## 进度

- [x] 现状调研，Codex 移植规格。
- [x] ccstatusline 行为规格与对照用例。
- [x] Claude Code 核心：入口、配置、渲染引擎、公共工具、`--hook`；01/02/09/10 中不依赖六组 widget 的用例全部 PASS 或 DEVIATION。单次渲染峰值 RSS 约 1.5 MB（原版 node 约 97 MB）。
- [ ] Claude Code 六组 widget（git、context、transcript、usage、misc、jj）。
- [ ] Codex 模式（分支 rs-codex）与合并。
- [ ] 评审、内存测量、切换配置。

## 风险

- ccstatusline 功能多，依赖时间、网络和 git 状态的输出只能部分自动对照。
- 静态非 PIE 可执行文件没有地址随机化。输入来自本机 Codex 与 Claude Code，风险较低。
