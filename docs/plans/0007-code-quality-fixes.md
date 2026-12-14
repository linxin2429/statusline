# 代码质量问题修复

修复全仓代码评审发现的问题：子进程管理、错误处理、测试策略、规格一致性、性能和可维护性。集成分支 `fix/code-quality`（`.worktree/quality`），5 个子任务各在自己的分支和 worktree 中修改，验证后合入集成分支，再并入 `main`。`main` 的 release 产物就是正在使用的状态栏，合入前必须在集成分支完成全部验证。

## 关键决策

| 问题 | 处理 |
| --- | --- |
| git、jj 不设超时 | 放弃与原版 `execSync` 的这一点一致。所有子进程改用 `sys` 的统一实现，git 与 jj 超时 5 秒（与原版 git-review 相同），超时按失败处理 |
| custom-command 超时留下孙进程 | 子进程放入独立进程组，超时杀整个进程组 |
| JS 空白规则 | `js_trim`、`is_js_space` 移到核心模块 `fmt.rs`，`widgets/common.rs` 重新导出，核心模块统一使用 |
| 对照测试 | 原版输出录制为 golden 文件，已登记差异的用例另存本程序认可的输出，离线逐字节比较；登记已过期的用例报出 |
| Codex 慢操作 | 渲染不等待 `gh`；配置不需要仓库信息时不启动 git |
| 子进程组与信号 | 子进程在独立进程组中运行，Claude Code 发给状态栏进程组的 SIGTERM 到不了它们，因此本进程收到 SIGTERM、SIGINT、SIGHUP 时先转发给运行中的子进程组再退出 |
| 与原版的关系 | 用户决定之后的迭代不再以 ccstatusline 为准，只改进本程序。golden 文件作为回归基线，有意的行为变化直接更新认可输出；原版自身的竞态（custom-command 不读 stdin 时偶尔输出 `[Exit: 0]`）不再处理 |

## 分工

| 分支 | 范围 |
| --- | --- |
| `fix/q-subprocess` | `sys.rs`、`git/repo.rs`、`git.rs`、`jj.rs`、`misc/command.rs`：统一子进程、超时、进程组、`root_dir_name` 去重、git 持久缓存测试、`pump` 部分写入测试 |
| `fix/q-core` | `src/claude/` 核心模块：stdin 错误、JS 空白规则、截断与渐变的扫描、`render.rs` 单元测试与拆分、widget 类型字符串、`terminal.rs` 重复读取、TZ 测试竞争核实 |
| `fix/q-widgets` | `git/review.rs`、`usage/`、`transcript/`、`context/effort.rs`、`misc/url.rs`、`git/remote.rs`：review 缓存原子写入、Retry-After 溢出、用量锁、curl 诊断、block 空结果缓存、重复代码 |
| `fix/q-codex` | `src/codex/`、`main.rs`、`integration_test.py`、`docs/codex/`：写超时、线程创建失败、PR 查询不阻塞渲染、按需查仓库、去重日志、平均值错误退避、`CODEX_HOME` 校验、`live.rs` 拆分、参数非 UTF-8 |
| `fix/q-tests` | `scripts/compare_ccstatusline.py`、`tests/ccstatusline/`、README 测试说明：golden 文件与离线比较、过期登记检查 |

## 验证标准

- `cargo fmt --check`、`cargo clippy --release --all-targets`、`cargo test --release` 全部通过。
- 对照脚本在线模式（与原版比较）和离线模式（与 golden 比较）均无 FAIL。
- `integration_test.py` 通过。
- 每项修复有对应测试或最小复现。

## 进度

- [x] 5 个子任务完成并各自验证
- [x] 合入集成分支。唯一冲突在 `widgets/common.rs`（两边各追加函数），两者都保留；新增的 8 个 JS 空白对照用例已录制 golden，与原版一致
- [x] 集成分支完整验证：fmt、clippy 0 警告、单元测试 256 通过 1 忽略、离线对照 PASS=484 DEVIATION=26 VOLATILE=9、`integration_test.py` 通过
- [x] 内存实测（`scripts/measure_memory.py`）与修改前持平：Codex 每个状态栏进程 RSS 约 5.1 MB、私有 0.3 MB；Claude Code 单次渲染峰值 RSS 约 4.7 MB
- [x] 并入 `main` 并重新构建 release

## 风险

- 多个分支同时修改 `widgets/common.rs`、`jj.rs` 等文件，合并时可能冲突，按各自分工的意图解决。
- 已登记差异用例的认可输出依赖最终代码，必须在全部合并后重新生成并核对。
