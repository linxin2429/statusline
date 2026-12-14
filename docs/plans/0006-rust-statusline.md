# Rust 状态栏

## 目标

用一个 Rust 可执行文件同时提供 Codex 和 Claude Code 的状态栏，尽量减少内存开销。

- Codex：替代 `provider.py`、`live_rate.py` 和共享服务 `rate_service.py`，功能不变。
- Claude Code：替代 `ccstatusline-zh` 2.2.25 作为 `statusLine.command`，读取同一份 `~/.config/ccstatusline/settings.json`（支持 `--config`），渲染输出与原版逐字节一致，包括全部 widget、powerline、flex 模式、颜色级别、缓存、后台刷新和 `--hook` 模式。

不在范围内：ccstatusline 的 TUI 配置界面、更新检查和安装器。配置文件格式保持兼容，用户继续用 `ccstatusline-zh` 的界面编辑配置。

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

## 验证标准

- 分词：与 tiktoken 0.12.0 逐 token 一致（定向用例、随机用例、全部码点）。
- Codex：Rust 单元测试覆盖原 Python 单元测试的场景；`integration_test.py` 改为驱动 Rust 可执行文件后全部通过，包括真实 TUI。
- Claude Code：`scripts/compare_ccstatusline.py` 对全部用例与原版逐字节一致（依赖当前时间或网络的用例除外）；单元测试覆盖渲染与各 widget。
- 内存：测量多个 Codex 状态栏进程在空闲和生成中的 RSS/PSS，以及 Claude Code 单次渲染的峰值 RSS，与原实现对比。

## 进度

- [x] 现状调研，Codex 移植规格。
- [ ] ccstatusline 行为规格与对照用例。
- [ ] 实现与测试。
- [ ] 评审、内存测量、切换配置。

## 风险

- ccstatusline 功能多，依赖时间、网络和 git 状态的输出只能部分自动对照。
- 静态非 PIE 可执行文件没有地址随机化。输入来自本机 Codex 与 Claude Code，风险较低。
