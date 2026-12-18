# statusline

Codex 和 Claude Code 共用的本地插件。两个客户端使用同一个 Rust 可执行文件。

| 命令 | 用途 |
| --- | --- |
| `statusline codex` | Codex 的 MCP 状态栏：与 Claude Code 共用 ccstatusline 配置和 widget，另有实时输出速率和本轮平均速率 |
| `statusline` | Claude Code 的 `statusLine` 命令，读取 ccstatusline-zh 2.2.25 格式的配置 |
| `statusline --hook` | Claude Code hook，记录技能调用，供 `skills` widget 显示 |

设计、进度与内存数据见 `docs/plans/0006-rust-statusline.md`，行为规格见 `docs/codex/` 与 `docs/ccstatusline/`。

## 安装和更新插件

在 Linux x86_64 上准备下述构建依赖、Bash、jq、Codex CLI 和 Claude Code。已验证 codex-cli 0.178.0 和 Claude Code 2.1.351。在仓库根目录运行

```sh
./scripts/install-plugins.sh
```

脚本构建 release，将程序放到 `plugins/statusline/bin/statusline`，把当前仓库注册为两端的本地市场 `statusline-local`，安装用户级插件 `statusline@statusline-local` 并比对程序内容。源码更新后重跑同一命令。插件清单的版本号需要与 Cargo 包版本一致。

首次安装还需按下面两节选择状态栏。脚本不覆盖已有的状态栏选择、刷新间隔或 hook。更新后新开会话加载新版本。请保留仓库目录，Claude Code 的本地插件直接从这里加载。可用 `codex plugin list --marketplace statusline-local` 和 `claude plugin list` 查看安装状态。

## 单独构建

需要 Rust（edition 2024）和静态 glibc（`glibc-static` 或 `libc6-dev`）。

```sh
cargo build --release
```

产物是 `target/x86_64-unknown-linux-gnu/release/statusline`。`.cargo/config.toml` 指定了目标平台，并静态链接 glibc、不生成 PIE；release 配置开启 LTO 并去掉符号。o200k_base 词表（`encodings/`）在构建时校验并嵌入可执行文件，运行时不需要 Python 或网络。

## 在 Codex 中使用

插件通过 `codex.mcp.json` 注册 `token_rate`。在 `~/.codex/config.toml` 对应的表中设置以下两项。若已手动注册本项目的 `[mcp_servers.token_rate]`，移除该表，让插件提供服务。

```toml
[features]
tui_extensions_statusline = true

[tui]
status_line_provider = { server = "token_rate", tool = "token_rate" }
```

Codex 从插件缓存启动状态栏进程。实时速率需要 Codex 共享 App Server（`$CODEX_HOME/app-server-control/app-server-control.sock`）。默认行中，`working` 是运行状态，旁边的 `~… t/s` 是实时输出速率。只统计助手文本增量，样本满 1 秒后显示，消息结束或停顿 2 秒后清空。没有实时样本时（工具运行、推理、空闲）显示本轮符合计时条件的消息平均速率，不带 `~`；本轮还没有这样的消息时只显示状态。

显示内容由 Claude Code 也在用的 `~/.config/ccstatusline/settings.json` 控制：Codex 使用其中的 `codex.lines`，格式与 `lines` 相同；没有 `codex.lines` 时使用内置的 Codex 默认行（模型与推理级别、项目名、剩余上下文、已用 token、速率、git 分支、PR）。颜色级别、powerline、分隔符等其他设置两边共用，配置无效时第一行前显示 `⚠ invalid config`。修改配置后下一次刷新即生效。

```json
{
  "version": 3,
  "lines": [[{ "id": "1", "type": "model" }]],
  "codex": {
    "lines": [[
      { "id": "1", "type": "model" },
      { "id": "2", "type": "separator" },
      { "id": "3", "type": "output-speed" }
    ]]
  }
}
```

- Codex `/statusline` 中选择的显示项不再起作用，只需在其中选择本状态栏作为提供者。
- 只有生效的 `codex.lines` 包含 `output-speed` 时，状态栏才为速率查询 SQLite、读取 rollout、连接共享 App Server。移除该组件后，下一次刷新就停止采集，已有观察端在唤醒或租约到期时退出。
- 常驻进程按工作目录复用 Git 和 PR/MR 查询结果。Git 默认有效期为 5 秒，可用 `gitCacheTtlSeconds` 调整。仓库、HEAD、index 或共享缓存变化后会重新检查。刷新后结果相同时，Codex 只在内存中续期。
- ccstatusline-zh 的配置界面保存时会删掉它不认识的 `codex` 键，所以 `codex.lines` 只能直接编辑 JSON。
- 如需单独指定 Codex 配置，在 `plugins/statusline/codex.mcp.json` 中设置 `"args": ["codex", "--config", "/绝对路径/settings.json"]`，重新安装。
- custom-command 在会话工作目录执行，收到的 JSON 与 Claude Code 的结构相同（会话、模型、上下文等由 Codex 快照转换而来），原始快照在顶层 `codex` 键中。

## 在 Claude Code 中使用

插件提供 `bin/statusline`。在 `~/.claude/settings.json` 中合并安装脚本输出的 `statusLine`，使用插件程序的绝对路径。如已有设置，只需替换 `command`。例如

```json
{
  "statusLine": {
    "type": "command",
    "command": "/path/to/repo/plugins/statusline/bin/statusline",
    "padding": 0
  }
}
```

状态栏的内容由配置文件 `~/.config/ccstatusline/settings.json` 控制，格式与 ccstatusline-zh 2.2.25 相同，支持全部 widget 及其选项、powerline、flex 模式、颜色级别、渐变和多行。可以用 `npx ccstatusline-zh` 的界面编辑这份配置，也可以直接改 JSON。用 `--config <路径>` 可指定其他配置文件。

旧版本配置只在内存中迁移，不写回文件。配置无效时使用默认配置，状态栏第一行前显示 `⚠ invalid config`，原因（带 JSON 路径，如 `lines[1][2].color: expected string`）写到 stderr。

- Git 和 transcript 缓存放在 `~/.cache/statusline/`。远程 URL 不写入磁盘缓存。访问旧 Git 缓存时会重写该文件。Git 查询或活动块扫描失败会向 stderr 报告错误并非零退出。
- 会话统计、标题、思考力度和缓存计时需要读取同一份 transcript 时共用增量扫描。只计入完整行的缓存进度，未换行的末条记录仍参与当次显示。单独使用 `cache-timer` 时优先从末尾查找，回扫超过 64 KiB 且末行完整时才保存结果，剩余时间按当次时钟计算。
- PR/MR 与用量沿用 `~/.cache/ccstatusline/`。PR/MR 在后台查询，首次查询和过期刷新时显示查询中，确认没有结果后显示无 PR/MR。`hideNoGit` 隐藏这两种提示，仍会安排刷新。失败时显示不可用，失败原因记在 `~/.cache/statusline/git-review.log`。查询结果和失败状态均保留 30 秒。
- 用量优先使用 stdin 中的 `rate_limits`。读取用量缓存前必须验证当前凭据的指纹，无凭据时不会显示其他账户的缓存数据。

使用 `skills` widget 时，在同一个 `settings.json` 中加入 hook：

```json
{
  "hooks": {
    "PreToolUse": [{ "matcher": "Skill", "hooks": [{ "type": "command", "command": "/path/to/repo/plugins/statusline/bin/statusline --hook" }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "/path/to/repo/plugins/statusline/bin/statusline --hook" }] }]
  }
}
```

技能记录写在 `~/.cache/ccstatusline/skills/`，与 ccstatusline 的 hook 通用。本程序写入时将技能目录权限限制为 0700，记录文件限制为 0600。

## 测试

```sh
# 单元测试（含与 tiktoken 0.12.0 的逐 token 对照）、端到端测试与静态检查
# fast 配置与 release 优化级别相同，但关闭 LTO、启用增量编译，改代码后几秒即可重新编译
cargo test --profile fast
cargo test --profile fast --test claude_git    # 只运行一个功能区
cargo clippy --profile fast --all-targets
cargo fmt --check

# Codex 实时速率：隔离环境中的端到端测试，需要 PATH 中的 codex，真实 TUI 用例需要 tmux
cargo build --release
python3 -m venv .venv && .venv/bin/pip install -r requirements.txt
.venv/bin/python -EsB -m unittest -v integration_test
```

端到端测试在 `tests/` 下按功能区划分（`claude_*.rs`、`codex_mcp.rs`），运行刚编译出的程序。每个用例使用独立的临时 HOME 和工作目录，git 使用真实命令，gh、glab、jj、curl、ssh 用脚本伪造，不访问网络，也不读取本机的 Claude 和 Codex 数据。依赖真实 codex 的实时速率由 `integration_test.py` 覆盖，它默认使用 release 产物，可用 `STATUSLINE` 环境变量指定其他可执行文件。

`scripts/tokenizer_fixture.py` 用 tiktoken 重新生成 `tests/tokenizer/` 下的分词对照数据。

`scripts/measure_memory.py` 测量 Rust 版与原实现的内存（`.venv/bin/python -EsB scripts/measure_memory.py`），需要集成测试的全部依赖，测 Claude Code 部分还需要 node 和全局安装的 ccstatusline-zh，结果记录在 `docs/plans/0006-rust-statusline.md`。
