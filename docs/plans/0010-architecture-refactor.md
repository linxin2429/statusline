# 架构重构：复用与可扩展性

在不改变渲染输出的前提下重整代码结构：消除跨模块的重复实现，把散落的字符串匹配换成编译器检查的注册表，让新增 widget、数据源、布局模式和宿主只需改一处。内存开销仍是第一优先，不引入新依赖。

集成分支 `refactor/architecture`（`.worktree/arch`）。每个工作包在自己的分支 `refactor/<id>` 和 worktree `.worktree/<id>` 中实现并自行验证，由 `.worktree/merge-into-integ.sh` 加锁合入集成分支（合入前在集成分支上完整验证，不通过则放弃合并），全部完成后并入 `main`。工作包的完整改动清单在 `.worktree/0010-plan.json`（不入库）。

## 目标结构

```mermaid
graph TD
  main[main.rs：只按宿主分派，返回 ExitCode] --> codex
  main --> claude
  subgraph 共享
    sys[sys.rs：capture / 流式 run / spawn_detached / env_absolute_dir]
    testing[testing.rs，仅测试：TempDir、脚本、串行锁、TZ 锁]
  end
  subgraph claude
    entry[mod.rs：Mode + parse_args]
    input[status.rs 有序 Normalized 树 + json_check.rs + settings.rs ItemKind]
    reg[widgets/mod.rs：各组 kinds! 表组成 Widget 注册表与 State]
    infra[fmt.rs JS 语义 / json.rs / jsonl.rs / cache.rs / paths.rs / time.rs]
    render[render/：mod + plain + powerline，Layout、Style、Overrides]
    style[colors.rs Sgr / ansi.rs runs / gradient.rs]
  end
  subgraph codex
    cmod[mod.rs：serve、Log.track、Lru]
    cmcp[mcp.rs：JSON-RPC 与 -32602]
    cpy[py.rs：Python 值语义]
    cstat[status.rs：只做组装]
    csrc[git.rs RepoCache / average / live]
  end
  claude --> sys
  codex --> sys
```

| 抽象 | 支持的扩展 |
| --- | --- |
| 每组 `kinds!` 表 + `Widget` 枚举 + `ItemKind` | 新增 widget 只加一行表项和一个 match 分支，漏写分支编译失败 |
| `widgets::State` 聚合，数据类型归属各组 | 新增组或数据源只动自己的模块 |
| `sys::capture` / `spawn_detached` | 新的外部命令数据源自动获得超时、进程组、输出上限 |
| `cache::Resumable` + `jsonl::for_each_marked_line` | 新的增量 transcript 读取器只写匹配串和逐行处理 |
| `render::Layout` + 自报的 `LineIndices` | 新布局模式是一个新模块加一个分支 |
| `Style` / `Overrides` / `Sgr` | 新样式属性或颜色语法只改一个类型 |
| 用量窗口表、review `Provider` 枚举 | 新的限额窗口或代码托管平台只加一项 |
| Codex `Part` 与返回数据的数据源 | 新状态项不碰数据源 |
| Claude `Mode` + `parse_args` | 新参数或内部子命令是一个变体 |

## 工作包

| 批次 | 工作包 | 依赖 | 范围 |
| --- | --- | --- | --- |
| 1 | `sys-test-foundation` | — | 统一子进程 capture API、`spawn_detached`、`env_absolute_dir`、全仓测试支持 `testing.rs` |
| 1 | `ansi-color-primitives` | — | ANSI 扫描 `runs`、`Sgr` 颜色序列化、渐变直接写缓冲、OSC 8 常量 |
| 2 | `claude-shared-helpers` | sys | `fmt` 统一 JS 语义、`json.rs` 键提取、`jsonl.rs` 增量扫描、`cache.rs` 原语、`paths.rs` 位置 |
| 2 | `codex-modules` | sys | `py.rs`、`mcp.rs` 参数校验、`RepoCache`、类型化状态与 RPC、拆分大文件、Python 测试客户端 |
| 3 | `widget-registry` | 批次 1、2 | 类型化注册表、`ItemKind`、`widgets::State`、精简 `RenderContext` |
| 4 | `render-engine` | registry | `render/` 拆分、自报行索引、`Style`、`Overrides` |
| 4 | `data-source-widgets` | registry | 用量窗口表、block-timer 归入 usage、`Provider`、不依赖 RenderContext 的 `Repo`、刷新日志 |
| 5 | `entry-and-input-schema` | 全部 | 宿主分派、`Mode`、单一 stdin schema、带完整路径的 JSON 校验 |

`codex-modules` 不依赖 Claude 侧的包，与 Claude 侧的依赖链并行；同时进行的工作包文件归属互不重叠。工作包规格写于 main 修复提交 `4a29363` 之前，实现时按当前代码核对：修复提交已完成的部分跳过，修复语义不得回退。

## 关键决策

- 渲染输出（stdout 与退出码）保持逐字节不变，离线 golden 对照是硬门槛。
- 刻意不合并 Claude 侧（JS 语义）与 Codex 侧（Python 语义）的真值、数字格式化函数，两边语义本来不同。
- 不引入 VCS trait：jj 与 git 语义差异大，共用小工具已足够。
- 注册表用 `macro_rules!`，不用 proc-macro，不加依赖。

有意的行为变化（均不影响正常渲染输出）：

| 工作包 | 变化 |
| --- | --- |
| sys-test-foundation | git-review 刷新子进程 `setsid` 失败时报错并删除锁，不再以未脱离会话的方式运行 |
| claude-shared-helpers | `fmt::num` 对 \|x\| ≥ 1e21 或非零 \|x\| < 1e-6 使用 JS 指数记法；session-name 缓存增加前缀指纹校验并改用绝对路径键（一次性重扫）；effort、session-name 缓存改用统一格式（一次性失效）；读取 `.claude.json` 的临时 I/O 错误不再被缓存为“无邮箱”；相对 `--config` 在 cwd 不可用时明确报错 |
| codex-modules | 仅日志：HEAD 读取成功后清除已记录的分支读取错误 |
| data-source-widgets | 刷新子进程的 stderr 写入 `~/.cache/statusline/git-review.log`（0600，超过 64 KiB 时清空），记录失败原因；内部参数格式错误时在 stderr 说明原因，退出码仍为 0；刷新时的 git 调用带 `GIT_OPTIONAL_LOCKS=0` |
| entry-and-input-schema | 同时带内部刷新参数与 `--version` 时按规格执行刷新；`--version` 不再需要有效的 HOME；配置校验错误信息带完整 JSON 路径，如 `lines[1][2].color: expected string`；stdin 为终端时的提示改为 `statusline: 这是 Claude Code 的状态栏命令…`，与其他错误格式一致 |

## 验证标准

- 每个工作包：`cargo fmt --check`、`cargo clippy --profile fast --all-targets` 0 警告、`cargo test --profile fast` 通过且测试数不减少（main 合入端到端测试后，`regression_test.py` 已迁入 `tests/*.rs`）；动到 Codex 时 `integration_test.py` 通过。
- 渲染输出不变：main 已删除对照脚本与 golden 文件，重构期间把它们从 `6ad622b` 导出到仓库外的 `.worktree/golden/`，用 `python3 .worktree/golden/scripts/compare_ccstatusline.py --offline <release 产物>` 对照，要求无 FAIL。导出文件不放回仓库。
- 合入脚本在集成分支上重跑以上检查。
- 全部完成后：上述全部检查、`scripts/measure_memory.py` 内存不高于基线（Codex 每进程 RSS 约 5.1 MB，Claude 单次渲染峰值约 4.7 MB）。

## 进度

- [x] 批次 1：sys-test-foundation、ansi-color-primitives（单测 263 通过，离线对照 PASS=484，集成测试通过）
- [x] 合入 main 的修复提交 4a29363（冲突在 git、session_name、blocks、fetch，保留修复行为并改用新接口；单测 268、离线对照 PASS=480 DEVIATION=30、回归 9 项、集成 9 项通过）
- [x] 批次 2：claude-shared-helpers、codex-modules（单测 278；Codex 每进程 RSS 4.6–5.5 MB，与基线持平）
- [x] 合入 main 的 fast 编译配置与对照测试删除（无冲突）
- [x] 批次 3：widget-registry（新增 widget 只需一行表项和一个 match 分支，漏写分支编译失败）
- [x] 批次 4：render-engine、data-source-widgets
- [x] 批次 5：entry-and-input-schema
- [x] 合入 main 的端到端测试：`blocks.rs` 冲突保留 main 的带路径错误信息并改用 `cache::mtime_ms`；按新行为更新 5 处 stderr 断言；stdin 校验路径恢复 `status.` 前缀（`json_check::Path::NamedRoot`）；`regression_test.py` 中由重构新增的刷新日志检查迁入 `tests/claude_git.rs`
- [x] 完整验证：fmt、clippy 0 警告；单测 296 项、端到端 292 项通过；golden 对照 PASS=480 DEVIATION=30 VOLATILE=9 无 FAIL；Codex 集成测试 9 项通过
- [x] 内存实测：Codex 每进程 RSS 空闲 4.5 MB、生成中峰值 5.1 MB、130 秒后 5.2 MB，私有 0.2–0.4 MB；Claude 单次渲染峰值 4.6–4.7 MB，均与基线持平
- [ ] 并入 `main` 并重新构建 release

## 风险

- 行索引改为渲染器自报，需用旧的计数函数作为测试基准证明等价后再删除。
- 用量缓存文件与 ccstatusline 共用，序列化的键顺序必须不变。
- stdin schema 改为有序树后，custom-command 收到的 JSON 必须逐字节不变。
