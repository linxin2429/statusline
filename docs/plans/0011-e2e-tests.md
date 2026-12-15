# 端到端测试

## 目标与范围

删除与原版 ccstatusline 的输出对照后，为本程序补一套自己的端到端测试，尽量覆盖全部用户可见场景：Claude Code 模式的入口与配置、渲染引擎、全部 widget、缓存与后台刷新、各类失败路径，以及 Codex 模式中不依赖真实 codex 的 MCP 协议部分（依赖 codex 的实时速率仍由 `integration_test.py` 覆盖）。

## 关键决策

- 用 Rust 集成测试（`tests/*.rs`），经 `CARGO_BIN_EXE_statusline` 运行刚编译出的程序，`cargo test --profile fast` 一并执行，不会测到过期产物。只从外部观察：参数、stdin、环境变量、文件和伪造命令，不依赖内部模块，重构时可直接用来验证行为不变。
- 每个用例一个沙箱（`tests/common/mod.rs` 的 `Sandbox`）：临时 HOME 与工作目录，清空环境后只设 HOME、PATH（伪造命令目录在前）、TZ=UTC、CCSTATUSLINE_WIDTH=120，并屏蔽系统级 git 配置。外部依赖全部可替换：git 用真实命令建临时仓库，gh、glab、jj、curl、ssh 用 sh 脚本伪造，不访问网络。
- 按功能区拆成独立的测试 crate，一个文件编译失败不影响其他区域单独运行（`--test <名称>`）。
- 期望值依据 `docs/ccstatusline/` 规格与代码确定，不照抄程序当前输出。本程序有意与原版不同的地方（见代码注释、`10-gaps.md`）按本程序的行为断言。确认是缺陷的场景先写成 `#[ignore = "bug: …"]` 的用例，修复后去掉 ignore。
- `regression_test.py` 的 6 个用例迁入 Rust 端到端测试后删除该文件（活动块扫描恢复的用例与 `claude_transcript.rs` 中已有用例重复，不再单独保留）。
- 只为与 JS、Python 逐字节一致、且实际输入不会出现的差异（`1e21` 以上或 `1e-7` 以下的数字格式、超过 2^53 的整数、`1e400`、孤立代理项、JSON 键顺序、`__proto__`）不写用例，也不修改程序。
- 发现并修复的缺陷：活动块扫描遇到不可读目录时错误信息不含路径；serde_json 解析小数时末位不精确（启用 `float_roundtrip`）。

## 功能区

| 文件 | 范围 | 规格 |
| --- | --- | --- |
| `claude_core.rs` | 参数、stdin 校验、配置加载与迁移、无效配置徽标、HOME 与 CLAUDE_CONFIG_DIR、`--hook`、输出封装、stdout 错误、终端宽度来源 | 01、09、10 |
| `claude_render.rs` | 颜色级别与格式、粗体、背景、padding、分隔符与 merge、覆盖色、minimalist、flex 与截断、多行、powerline、渐变、Unicode 宽度 | 02 |
| `claude_git.rs` | 全部 git widget、git 缓存、git-review 与 git-ci-status 的后台刷新与退避 | 03 |
| `claude_context.rs` | 模型、token、上下文、费用、思考强度等由 stdin 与设置文件决定的 widget | 04 |
| `claude_transcript.rs` | 速度、会话时长、活动块、压缩次数、缓存计时等由 transcript 决定的 widget | 05 |
| `claude_usage.rs` | 用量与重置计时：stdin rate_limits、用量 API（伪造 curl）、凭据、缓存与错误 | 06 |
| `claude_misc.rs`、`claude_jj.rs` | 杂项 widget（自定义命令、链接、技能、会话名等）与 jj widget | 07、08 |
| `codex_mcp.rs` | Codex 模式：MCP 协议、参数校验、CODEX_HOME、token_rate 快照渲染、无 Daemon 时的表现 | `docs/codex/` |

## 验证标准

- `cargo test --profile fast` 全部通过，每个端到端文件连续运行 3 次结果一致；`cargo clippy --profile fast --all-targets` 无警告，`cargo fmt --check` 通过。
- 整套端到端测试的耗时保持在十几秒以内。
- release 配置下同样通过。

## 进度

- [x] 测试设施与冒烟用例
- [x] 各功能区用例：共 292 个（core 41、render 32、git 41、context 33、transcript 33、usage 31、misc 42、jj 12、codex 27），完整运行约 6 秒（jj 超时用例约 5 秒，各文件并行）
- [x] 汇总缺陷并修复
- [x] 迁移并删除 `regression_test.py`，更新 README
- [x] 完整验证、合并：fast 与 release 下 553 项（含单元测试）通过，端到端各文件连续 3 次一致；clippy、fmt 通过；Codex 集成 9 项通过
