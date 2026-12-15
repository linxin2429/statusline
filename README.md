# statusline

一个 Rust 可执行文件，提供两种状态栏：

| 命令 | 用途 |
| --- | --- |
| `statusline codex` | Codex 的 MCP 状态栏：与 Claude Code 共用 ccstatusline 配置和 widget，另有实时输出速率和本轮平均速率 |
| `statusline` | Claude Code 的 `statusLine` 命令，读取 ccstatusline-zh 2.2.25 格式的配置 |
| `statusline --hook` | Claude Code hook，记录技能调用，供 `skills` widget 显示 |

设计、进度与内存数据见 `docs/plans/0006-rust-statusline.md`，行为规格见 `docs/codex/` 与 `docs/ccstatusline/`。

## 构建

需要 Rust（edition 2024）和静态 glibc（`glibc-static` 或 `libc6-dev`）。

```sh
cargo build --release
```

产物是 `target/x86_64-unknown-linux-gnu/release/statusline`。`.cargo/config.toml` 指定了目标平台，并静态链接 glibc、不生成 PIE；release 配置开启 LTO 并去掉符号。o200k_base 词表（`encodings/`）在构建时校验并嵌入可执行文件，运行时不需要 Python 或网络。

## 在 Codex 中使用

在 `~/.codex/config.toml` 中注册 MCP 服务，并把 TUI 状态栏交给它：

```toml
[features]
tui_extensions_statusline = true

[mcp_servers.token_rate]
command = "/path/to/statusline"
args = ["codex"]
env_vars = ["CODEX_HOME"]
omit_tools_from = ["direct", "deferred", "code_mode"]

[tui]
status_line_provider = { server = "token_rate", tool = "token_rate" }
```

Codex 为每个工作目录启动一个状态栏进程。实时速率需要 Codex 共享 App Server（`$CODEX_HOME/app-server-control/app-server-control.sock`）；没有时生成中不显示速率。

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
- ccstatusline-zh 的配置界面保存时会删掉它不认识的 `codex` 键，所以 `codex.lines` 只能直接编辑 JSON。
- 用 `args = ["codex", "--config", "/path/to/settings.json"]` 可让 Codex 使用另一份配置文件。
- custom-command 收到的 JSON 与 Claude Code 的结构相同（会话、模型、上下文等由 Codex 快照转换而来），原始快照在顶层 `codex` 键中。

## 在 Claude Code 中使用

在 `~/.claude/settings.json` 中设置：

```json
{
  "statusLine": {
    "type": "command",
    "command": "/path/to/statusline",
    "padding": 0
  }
}
```

状态栏的内容由配置文件 `~/.config/ccstatusline/settings.json` 控制，格式与 ccstatusline-zh 2.2.25 相同，支持全部 widget 及其选项、powerline、flex 模式、颜色级别、渐变和多行。可以用 `npx ccstatusline-zh` 的界面编辑这份配置，也可以直接改 JSON。用 `--config <路径>` 可指定其他配置文件。

旧版本配置只在内存中迁移，不写回文件。配置无效时使用默认配置，状态栏第一行前显示 `⚠ invalid config`，原因（带 JSON 路径，如 `lines[1][2].color: expected string`）写到 stderr。

- Git 和 transcript 缓存放在 `~/.cache/statusline/`。远程 URL 仅在渲染时解析，不写入磁盘缓存。访问旧 Git 缓存时会重写该文件。Git 查询或活动块扫描失败会向 stderr 报告错误并非零退出。
- PR/MR 与用量沿用 `~/.cache/ccstatusline/`。PR/MR 在后台查询，首次查询和过期刷新时显示查询中，确认没有结果后显示无 PR/MR，查询失败时显示不可用，失败原因记在 `~/.cache/statusline/git-review.log`。查询结果和失败状态均保留 30 秒。
- 用量优先使用 stdin 中的 `rate_limits`。读取用量缓存前必须验证当前凭据的指纹，无凭据时不会显示其他账户的缓存数据。

使用 `skills` widget 时，在同一个 `settings.json` 中加入 hook：

```json
{
  "hooks": {
    "PreToolUse": [{ "matcher": "Skill", "hooks": [{ "type": "command", "command": "/path/to/statusline --hook" }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "/path/to/statusline --hook" }] }]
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
