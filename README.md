# statusline

一个 Rust 可执行文件，提供两种状态栏：

| 命令 | 用途 |
| --- | --- |
| `statusline codex` | Codex 的 MCP 状态栏：模型、上下文、git 与 PR、实时输出速率和本轮平均速率 |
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

Codex 为每个工作目录启动一个状态栏进程。实时速率需要 Codex 共享 App Server（`$CODEX_HOME/app-server-control/app-server-control.sock`）；没有时只显示状态文字。git 与 PR 信息使用 `/usr/bin/git` 和 `/usr/bin/gh`。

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

旧版本配置只在内存中迁移，不写回文件。与原版的已知差异见 `tests/ccstatusline/deviations.txt`。

- Git 和 transcript 缓存放在 `~/.cache/statusline/`。远程 URL 仅在渲染时解析，不写入磁盘缓存。访问旧 Git 缓存时会重写该文件。Git 查询或活动块扫描失败会向 stderr 报告错误并非零退出。
- PR/MR 与用量沿用 `~/.cache/ccstatusline/`。PR/MR 在后台查询，首次查询和过期刷新时显示查询中，确认没有结果后显示无 PR/MR，查询失败时显示不可用。查询结果和失败状态均保留 30 秒。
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
# 单元测试（含与 tiktoken 0.12.0 的逐 token 对照）与静态检查
# fast 配置与 release 优化级别相同，但关闭 LTO、启用增量编译，改代码后几秒即可重新编译
cargo test --profile fast
cargo clippy --profile fast --all-targets
cargo fmt --check

# Claude Code 隔离回归测试，使用临时仓库与模拟命令
cargo build --release
python3 -B -m unittest -v regression_test

# Claude Code 对照测试，候选程序默认为 release 产物
python3 scripts/compare_ccstatusline.py                  # 在线：与原版比较，需要 node 和全局安装的 ccstatusline-zh
python3 scripts/compare_ccstatusline.py --offline        # 离线：与录制的 golden 文件比较
python3 scripts/compare_ccstatusline.py --only 03-git --show
python3 scripts/compare_ccstatusline.py --record         # 运行原版，重新录制 expected/
python3 scripts/compare_ccstatusline.py --accept         # 运行本程序，重新录制登记用例的 accepted/

# Codex：隔离环境中的端到端测试，需要 PATH 中的 codex，真实 TUI 用例需要 tmux
python3 -m venv .venv && .venv/bin/pip install -r requirements.txt
.venv/bin/python -EsB -m unittest -v integration_test
```

对照脚本的用例在 `tests/ccstatusline/cases/`，原版的输出（stdout 与退出码）录制在 `expected/`。`deviations.txt` 登记的已知差异用例另有本程序认可的输出 `accepted/`，本程序必须与它逐字节一致；改动登记用例的行为后用 `--accept` 重新录制，并审阅 diff。在线模式以原版实时输出为参照，离线模式以 `expected/` 为参照，结果为：

| 结果 | 含义 |
| --- | --- |
| PASS | 与参照一致 |
| DEVIATION | 登记用例，与认可输出一致 |
| STALE | 登记用例已与参照一致，应删除登记和认可输出 |
| FAIL | 未登记用例与参照不同，或登记用例与认可输出不同，打印差异 |
| VOLATILE | 依赖当前时间或运行环境，不录制、不比较，打印输出供人工核对 |
| GOLDEN | 仅在线模式：原版输出与 `expected/` 不同，原版环境变化或录制过期 |
| ERROR | 执行环境、用例或启动出错，跳过相关比较与录制 |

有 FAIL、STALE、GOLDEN 或 ERROR 时退出码非 0。对照脚本需要可用的 systemd 用户实例，每次运行先自检，再由监督进程单独报告被测程序的退出码。用例运行在固定目录 `/tmp/ccsl-compare`，同一时间只能运行一个对照。集成测试默认使用 release 产物，可用 `STATUSLINE` 环境变量指定其他可执行文件。

`scripts/tokenizer_fixture.py` 用 tiktoken 重新生成 `tests/tokenizer/` 下的分词对照数据。

`scripts/measure_memory.py` 测量 Rust 版与原实现的内存（`.venv/bin/python -EsB scripts/measure_memory.py`），需要上面两项测试的全部依赖，结果记录在 `docs/plans/0006-rust-statusline.md`。
