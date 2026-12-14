# 09 Claude Code 接入与对照工具

本文覆盖三部分：Claude Code（2.1.346）调用 statusLine 命令的协议、ccstatusline-zh 2.2.25 的进程入口与输出封装（含终端宽度探测、`--hook` 模式），以及差异对照脚本 `scripts/compare_ccstatusline.py`。各 widget 的渲染细节、颜色、flex 截断和配置迁移由其他编号的规格负责，这里只引用。

协议部分的证据来源：Claude Code 是 Bun 编译的原生二进制（`bin/claude.exe`），JS 以字节码形式存放，无法直接阅读源码。因此本节结论来自隔离环境中的实测：使用独立 HOME、假 API key，`ANTHROPIC_BASE_URL` 指向本地 mock 服务，其余流量指向不可达代理，在 tmux 中运行 `claude`，statusLine 命令换成记录 stdin、环境、fd 和进程信息的探针脚本。设置项说明文字取自二进制中的字符串表。

## 1. Claude Code 调用协议

### 1.1 配置

`~/.claude/settings.json`（或项目级 settings）中的 `statusLine`：

| 字段 | 含义 | 实测 |
| --- | --- | --- |
| `type` | 固定 `"command"` | |
| `command` | 交给 `/bin/sh -c` 执行的命令字符串 | 父进程是 `/bin/sh -c <command>` |
| `padding` | 状态行左右各额外留出的列数 | 见 1.6 |
| `refreshInterval` | 设置说明为 “Re-run the status line command every N seconds in addition to event-driven updates” | `1`、`2`、`5` 都按秒精确周期运行；`0.5` 不产生周期刷新（只在事件时运行） |

用户当前配置为 `{"type":"command","command":"ccstatusline-zh","padding":0,"refreshInterval":10}`。

不运行状态行的情况（来自二进制中的提示字符串）：
- 工作区信任未接受：“Status line command skipped: workspace trust not accepted”。
- `disableAllHooks: true`：“Status line is configured but disableAllHooks is true”。

另有一个设置用来隐藏内置的 `-- INSERT --` 指示，说明文字是 “Use this when your status line script renders `vim.mode` itself”，但键名未确认。它与渲染无关。

### 1.2 进程环境

- 执行方式：`/bin/sh -c "<command>"`，新建会话（sid 等于 sh 的 pid），**没有控制终端**（`ps -o tty=` 为 `?`）。
- stdin、stdout、stderr 都是 **Unix socket**，不是 pipe。实现只能按“读到 EOF”处理 stdin，不能假定是 pipe 或文件。
- 工作目录等于会话的当前目录，即 stdin 的 `cwd`。使用 `--worktree` 时是 worktree 路径。
- 环境变量：继承 claude 进程自身的全部环境，另外附加以下变量（实测）：

| 变量 | 示例 / 含义 |
| --- | --- |
| `COLUMNS`、`LINES` | 启动该次命令时 claude 所在终端的尺寸；窗口调整后的下一次调用为新值 |
| `CLAUDECODE=1`、`CLAUDE_CODE_ENTRYPOINT=cli`、`AI_AGENT=claude-code_2-1-346_harness` | |
| `CLAUDE_CODE_SESSION_ID`、`CLAUDE_PROJECT_DIR`、`CLAUDE_PID`、`CLAUDE_EFFORT` | |
| `CLAUDE_CODE_CHILD_SESSION=1`、`CLAUDE_CODE_SESSION_ATTENDED=1`、`CLAUDE_CODE_MESSAGING_SOCKET`、`CLAUDE_CODE_MESSAGING_TOKEN`、`CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS=0`、`COREPACK_ENABLE_AUTO_PIN=0`、`NoDefaultCurrentDirectoryInExePath=1` | 与渲染无关 |

ccstatusline 不读取 `COLUMNS`。它的宽度来自祖先进程 claude 的 tty（见第 3 节），两者数值相同。

### 1.3 stdin

Claude Code 写入**一行紧凑 JSON 加 `\n`**，然后关闭 stdin。2.1.346 实测的完整字段如下：

| 字段 | 类型 / 实测值 | StatusJSONSchema |
| --- | --- | --- |
| `session_id` | string (UUID) | 有 |
| `transcript_path` | `~/.claude/projects/<由 cwd 转换的目录名>/<session_id>.jsonl`，实测 `/tmp/ccprobe/env/work` 对应 `-tmp-ccprobe-env-work` | 有 |
| `cwd` | string | 有 |
| `prompt_id` | string，首次提交 prompt 后出现 | **新增** |
| `effort` | `{"level":"medium"}` | 有 |
| `model` | `{"id":"claude-opus-5-5","display_name":"Opus 5.5"}`，始终为对象 | 有（schema 也接受字符串） |
| `workspace` | `{"current_dir","project_dir","added_dirs":[],"git_worktree"?}` | `added_dirs`、`git_worktree` **新增**（被 zod 丢弃） |
| `version` | `"2.1.346"` | 有 |
| `output_style` | `{"name":"default"}` | 有 |
| `cost` | `total_cost_usd`、`total_duration_ms`、`total_api_duration_ms`、`total_lines_added`、`total_lines_removed`，都是数字 | 有 |
| `context_window` | `total_input_tokens`、`total_output_tokens`、`context_window_size`、`current_usage`、`used_percentage`、`remaining_percentage`；启动时 `current_usage`、`used_percentage`、`remaining_percentage` 为 `null`，一轮对话后 `current_usage` 是含 `input_tokens/output_tokens/cache_creation_input_tokens/cache_read_input_tokens` 的对象，百分比为整数 | 有 |
| `exceeds_200k_tokens` | bool | **新增** |
| `prompt_cache` | `{"warm","caching_observed","ttl":"5m","expires_at"(epoch 秒),"requests","misses","expected_rebuilds","hit_ratio","cache_write_tokens","miss_recache_tokens","last_miss_at","last_miss_cause","miss_causes":{},"recache_tokens_if_cold"}`，首次 API 响应后出现 | **新增** |
| `fast_mode` | bool | **新增** |
| `thinking` | `{"enabled":true}` | **新增** |
| `vim` | `{"mode":"INSERT"\|"NORMAL"}`，仅 vim 编辑模式 | 有 |
| `worktree` | `{"name","path","branch","original_cwd","original_branch"}`，仅 `--worktree` | 有 |
| `agent` | `{"name":"rev"}`，仅 `--agent` | **新增** |
| `agent_type` | string，仅 `--agent` | **新增** |
| `session_name` | string，`-n`/`/rename` 设置后出现 | **新增**（原版 session-name widget 读 transcript 的 `customTitle`，不读此字段） |
| `rate_limits` | 仅 claude.ai 订阅账户；本次用 API key 未能实测 | 有 |
| `hook_event_name` | 2.1.346 **不再发送** | 有（可选） |

原版只使用 schema 中声明的字段。新增字段在顶层（`looseObject`）被保留但没有 widget 读取，嵌套对象中的未声明键被 zod 丢弃。Rust 实现可以忽略所有新增字段，输出不受影响。

### 1.4 触发时机

实测（未设置 `refreshInterval` 时）：

| 事件 | 是否运行 | 延迟 |
| --- | --- | --- |
| 启动 | 是，通常连续两次（约 0.3 s 间隔） | |
| 提交 prompt / 收到助手消息 | 是，一轮内两次 | 约 0.6–1 s |
| 权限模式切换（Shift+Tab） | 是 | 约 0.3 s |
| vim 模式切换（Esc） | 是 | |
| 终端尺寸变化 | 是，新 `COLUMNS` | 约 0.3 s |
| 输入文字 | 否 | |

事件触发有约 300 ms 的防抖。设置 `refreshInterval: N` 后，另外每 N 秒运行一次，周期稳定，不因事件而重置。

### 1.5 并发、取消与超时

- 新一次运行开始时，仍在运行的上一次会收到 **SIGTERM**。实测孙进程也收到了，说明信号发给整个进程组。被取消的那次输出不会显示。
- 没有其他运行打断时，单次运行 13 s 仍正常完成并显示，未观察到更短的超时。
- 只有在进程退出后才读取输出；中途打印的内容不会提前显示。

状态行程序必须足够快（远小于事件间隔），被 SIGTERM 打断时不能留下写了一半的缓存文件。原版写缓存都用“写临时文件再 rename”。

### 1.6 输出显示规则

| 规则 | 实测 |
| --- | --- |
| 退出码 | 被忽略；退出码 1 时 stdout 仍显示 |
| stderr | 不显示 |
| 多行 | 按 `\n` 分行，逐行显示；最后一行没有 `\n` 也显示 |
| 每行首尾空白 | 被裁剪（JS `trim`，包括 U+00A0）。因此行首的空格和 NBSP 都会消失；行首若是 `\x1b[0m`，后面的 NBSP 会保留 |
| 空行 | 可见文本裁剪后为空的行（包括只有 SGR 的行，如 `\x1b[0m` 或 `\x1b[0m\xa0`）被丢弃 |
| 空输出 | 状态行区域显示为空 |
| ANSI | SGR 保留，**SGR 状态跨行延续**（上一行未关闭的背景色会带到下一行）；OSC 8 超链接保留；没有前景色的文字以 Claude 的暗灰色（256 色 246）显示 |
| Tab | 展开为空格（按 8 列制表位） |
| 宽度 | 每行左侧缩进 `2 + padding` 列，可用宽度为 `COLUMNS - 4 - 2*padding`，超出部分截断并以 `…` 结尾。例：120 列、padding 0 时一行最多 115 个字符加 `…`；padding 3 时最多 109 个加 `…` |

原版每行以 `\x1b[0m` 开头，并把所有 U+0020 换成 U+00A0（见 2.4），正是为了让行首空白和内部连续空格不被 Claude 裁剪或合并，并重置上一行遗留的 SGR 状态。

## 2. ccstatusline 进程入口（渲染路径）

`ccstatusline-zh` 的 bin 是 `#!/usr/bin/env node`，即用 node 运行 bundle。

### 2.1 参数处理顺序（`main`）

1. argv 中存在 `--internal-refresh-git-review-cache` 时，读取其后 3 个参数 `cwd mode lockPath`。`mode` 必须是 `metadata` 或 `checks`，否则什么都不做直接返回。这是 git review 缓存的后台刷新子进程入口，由其他规格负责。
2. `--version`：输出 `2.2.25\n`，退出码 0。
3. `--config <path>`：`path.resolve(path)` 后作为配置路径，并从 argv 中移除。若缺少值或值以 `--` 开头，stderr 输出 `--config requires a file path argument`，退出码 1。未提供时使用 `$HOME/.config/ccstatusline/settings.json`（`os.homedir()`，即 `HOME`）。
4. `--hook`：进入 2.6 的 hook 模式。
5. stdin 不是 TTY 时：读入全部 stdin（UTF-8）。
   - 内容为空或 `trim()` 后为空：stderr 输出 `No input received`，退出码 1。
   - 否则依次执行 `JSON.parse`、`StatusJSONSchema.safeParse` 和渲染。
6. stdin 是 TTY：启动 TUI，不在范围内。

错误路径（stdout 都为空，除非渲染途中出错）：

```js
const result2 = StatusJSONSchema.safeParse(JSON.parse(input));
if (!result2.success) {
  console.error("Invalid status JSON format:", result2.error.message);
  process.exit(1);
}
await renderMultipleLines(result2.data);
// JSON.parse 或渲染中抛出的任何异常：
console.error("Error parsing JSON:", error51); process.exit(1);
```

渲染途中抛出的异常同样走 `Error parsing JSON` 分支，退出码为 1，但此前已经 `console.log` 的行仍留在 stdout。stderr 的内容不参与对照。

### 2.2 StatusJSONSchema 解析规则

`CoercedNumberSchema`：值为字符串时先 `trim()`。trim 后非空且 `Number(trimmed)` 为有限数，就换成该数字；否则保留原字符串，随后的 number 校验失败，整个输入判为无效（退出码 1）。按 JS `Number()` 的规则，`"0x10"` 得 16，`"1e3"` 得 1000，`" 1.25 "` 得 1.25，`"Infinity"`、`"abc"`、`"  "` 都会失败。非字符串值不转换，必须本身就是 number（布尔值失败）。

可空性（写成 `nullable` 的字段可以为 `null`，其余字段出现 `null` 时校验失败）：

| 字段 | 可为 null |
| --- | --- |
| `hook_event_name`、`session_id`、`transcript_path`、`cwd`、`version` | 否（string） |
| `model` | 否；string 或 `{id?: string, display_name?: string}` |
| `workspace` | 否；`{current_dir?: string, project_dir?: string}` |
| `output_style` | 否；`{name?: string}` |
| `effort` | 是；`level` 也可为 null |
| `cost` 及其 5 个数字字段 | 否 |
| `context_window` | 是；`context_window_size`、`total_input_tokens`、`total_output_tokens`、`used_percentage`、`remaining_percentage`、`current_usage` 可为 null；`current_usage` 也可以是数字，或含 4 个可选数字字段的对象 |
| `vim` | 是；`mode?: string` |
| `worktree` | 是；5 个可选 string 字段 |
| `rate_limits` | 是；`five_hour`、`seven_day` 不可为 null，`seven_day_sonnet`、`seven_day_opus` 可为 null；周期对象内 `used_percentage`、`resets_at` 可为 null |

顶层是 `looseObject`，未知键保留；嵌套对象是普通 `object`，未知键被丢弃，不报错。

### 2.3 渲染前准备（`renderMultipleLines`）

1. `loadSettings()`。配置文件缺失时写入默认配置（stderr：`Default settings written to <path>`）。JSON 或 schema 不合法时使用内存默认值并记录 `configError`（文件不动）。v1/v2 配置迁移后写回。细节见 01 号规格。
2. `chalk.level = settings.colorLevel`。环境变量 `FORCE_COLOR`、`NO_COLOR`、`TERM` 对输出没有影响（已实测）。
3. 按需预取数据，依次为：`getTokenMetrics(transcript_path)`；只有存在 session-clock 且 `cost.total_duration_ms` 不是有限非负数时才调用 `getSessionDuration`；`prefetchUsageDataIfNeeded`；有 speed widget 时调用 `getSpeedMetricsCollection`；`session_id` 存在时调用 `getSkillsMetrics`；有 compaction-counter 时调用 `getCompactionStats`。各项由对应规格负责。
4. `terminalWidth: getTerminalWidth()` 在每次运行中只探测一次（见第 3 节）。terminal-width widget 在值为 null 时会再探测一次。

### 2.4 输出封装

```js
for (let i = 0; i < lines.length; i++) {
  const lineItems = lines[i];
  if (lineItems && lineItems.length > 0) {
    let line = renderStatusLine(lineItems, settings, lineContext, preRenderedWidgets, preCalculatedMaxWidths);
    const strippedLine = getVisibleText(line).trim();
    if (strippedLine.length > 0) {
      if (configError && !configBadgePrepended) {
        line = `${buildConfigWarningBadge(settings.colorLevel)} | ${line}`;
        configBadgePrepended = true;
      }
      let outputLine = line.replace(/ /g, " ");
      outputLine = "\x1B[0m" + outputLine;
      console.log(outputLine);
      // 推进 globalSeparatorIndex / powerline 索引（见渲染规格）
    }
  }
}
if (configError && !configBadgePrepended) {
  console.log("\x1B[0m" + buildConfigWarningBadge(settings.colorLevel).replace(/ /g, " "));
}
```

- `buildConfigWarningBadge(level)` 等于 `applyColors("⚠ invalid config", "red", undefined, false, getColorLevelString(level))`。colorLevel 为 2 时输出 `\x1b[38;5;160m⚠ invalid config\x1b[39m`。徽标后的 ` | ` 是普通空格，随后与整行一起换成 NBSP。
- 只替换 U+0020，其他空白（如 Tab）保留。
- 每行输出 `\x1b[0m` + 内容 + `\n`。空数组的行和可见文本为空的行都不输出，也不推进全局分隔符和 powerline 索引。
- `getVisibleText` 去掉 ANSI 转义（定义见 ansi.ts 的规格）。`trim()` 是 JS 语义：去掉 `\t\n\v\f\r`、空格、U+00A0、U+FEFF、U+1680、U+2000–U+200A、U+2028、U+2029、U+202F、U+205F、U+3000。Rust 的 `str::trim` 用的是 Unicode `White_Space` 属性，多了 U+0085，少了 U+FEFF，需要自己实现。
- 单独输出徽标的分支实际上走不到：配置出错时使用默认 lines，默认行中的 git-branch/git-changes 在非 git 目录也输出“无 Git”（见用例 17），但实现中仍应保留该分支。
- **updatemessage**：所有行输出后，若 `settings.updatemessage?.message` 存在、trim 后非空，且 `remaining > 0`，就**原样**输出 `message + "\n"`（不加 `\x1b[0m`，不替换空格）。随后：
  - `remaining - 1 <= 0`：删除 `updatemessage` 后调用 `saveSettings`。
  - 否则保存 `remaining - 1`。

  `saveSettings` 做两件事：一是以 `JSON.stringify(settings, null, 2)` 原子写回配置，写入 `version: 3`，不带结尾换行，先写临时文件 `<name>.<pid>.<ms>.tmp` 再 rename，遇到符号链接时写到链接目标；二是调用 `syncWidgetHooks`，重写 Claude 的 `settings.json`（见 2.6）。原 Claude settings 不存在时会创建内容为 `{}` 的文件；存在时先备份到 `settings.json.bak`。默认配置本身没有 updatemessage；v1 迁移会生成 `ccstatusline updated to v2.0.2, 5hr block timer widget added`（用例 13）。
- 退出码 0。例外：updatemessage 递减时写回配置失败，异常落入 `main` 的 catch，已输出的行和 message 保留，退出码 1（见 01 §5.4、用例 `10-gaps-06`）。

### 2.5 原版运行开销（实测）

node 24 运行 bundle，渲染用户的 2 行配置：最大 RSS 约 98 MB，耗时约 0.19 s；未设 `CCSTATUSLINE_WIDTH` 时为 0.27 s，多出的时间花在宽度探测的 ps/stty 子进程上。用 bun 运行时 RSS 约 159 MB。

### 2.6 `--hook` 模式与 Claude 设置中的 hook

`ccstatusline-zh --hook` 由 Claude Code 的 hook 调用，stdin 是 hook 事件 JSON：

```js
const data = JSON.parse(input);
const sessionId = data.session_id;
if (!sessionId) return;
let skillName = "";
if (data.hook_event_name === "PreToolUse" && data.tool_name === "Skill") {
  skillName = data.tool_input?.skill ?? "";
} else if (data.hook_event_name === "UserPromptSubmit") {
  const match = /^\/([a-zA-Z0-9_:-]+)(?:\s|$)/.exec(data.prompt ?? "");
  if (match) skillName = match[1] ?? "";
}
if (!skillName) return;
// 追加一行到 $HOME/.cache/ccstatusline/skills/skills-<session_id>.jsonl（目录递归创建）
JSON.stringify({ timestamp: new Date().toISOString(), session_id: sessionId, skill: skillName, source: data.hook_event_name }) + "\n"
```

- stdin 为 TTY 或读取失败时 input 为 null，直接返回。任何异常都会被吞掉。stdout 无输出，退出码 0。
- 渲染时 `getSkillsMetrics(session_id)` 读取同一文件，规则见 skills 相关规格。
- hook 注册（`syncWidgetHooks`）：对配置中所有带 `getHooks()` 的 widget（目前只有 `skills`，事件为 `PreToolUse` matcher `Skill` 和 `UserPromptSubmit`）去重后，在 Claude `settings.json` 的 `hooks` 中写入：

  ```json
  {"_tag": "ccstatusline-managed", "matcher": "Skill", "hooks": [{"type": "command", "command": "<statusLine.command> --hook"}]}
  ```

  写入前先删除所有 `_tag` 为 `ccstatusline-managed` 的条目，以及命令匹配 `/ccstatusline.* --hook(?:\s|$)/` 的旧 hook。`statusLine.command` 不存在时只做删除。正常渲染路径只有 updatemessage 会触发这一步。改用 Rust 程序后，`statusLine.command` 为 Rust 程序路径时生成的 hook 命令是 `<rust> --hook`，所以 Rust 程序必须支持 `--hook`。

### 2.7 Claude Code 文件位置（多个 widget 共用）

```js
function getClaudeConfigDir() {
  const envConfigDir = process.env.CLAUDE_CONFIG_DIR;
  if (envConfigDir) {
    try {
      const resolvedPath = path.resolve(envConfigDir);
      if (fs.existsSync(resolvedPath)) {
        if (fs.statSync(resolvedPath).isDirectory()) return resolvedPath;
      } else {
        return resolvedPath;            // 不存在也采用
      }
    } catch {}
  }
  return path.join(os.homedir(), ".claude");   // 存在但不是目录时回到默认
}
function getClaudeJsonPath() {
  const configDir = getClaudeConfigDir();
  const envConfigDir = process.env.CLAUDE_CONFIG_DIR;
  if (envConfigDir && configDir === path.resolve(envConfigDir)) return path.join(configDir, ".claude.json");
  return path.join(path.dirname(configDir), ".claude.json");   // 默认 ~/.claude.json
}
```

| 使用者 | 文件 |
| --- | --- |
| usage 拉取 | `<configDir>/.credentials.json` |
| transcript 目录扫描、block 缓存 | `<configDir>/projects`、block 缓存路径（见 05 号规格） |
| claude-account-email | `getClaudeJsonPath()` |
| thinking-effort | `<configDir>/settings.json`（`loadClaudeSettingsSync`） |
| voice-status、sandbox-status | 按顺序查找第一个定义了该键的文件：`<cwd>/.claude/settings.local.json`、`<cwd>/.claude/settings.json`、`<configDir>/settings.local.json`、`<configDir>/settings.json`；都没有定义但有文件存在时为 `{enabled:false}`，一个文件都不存在时为 null |
| remote-control-status | `<configDir>/sessions/*.json` 中 `sessionId` 等于当前会话的条目，`bridgeSessionId` 为非空字符串时为 enabled |

### 2.8 渲染路径读取的环境变量

| 变量 | 用途 |
| --- | --- |
| `HOME` | 默认配置路径、`~/.cache/ccstatusline/*` 缓存、`~/.claude` |
| `CCSTATUSLINE_WIDTH` | 终端宽度覆盖（第 3 节） |
| `CCSTATUSLINE_CONTEXT_SIZE_FALLBACK` | 无法确定上下文窗口时使用的大小，`parseInt` 后大于 0 时生效，默认 200000 |
| `CLAUDE_CONFIG_DIR` | 见 2.7 |
| `HTTPS_PROXY` | usage API 请求的代理（见 usage 规格） |
| `TERM`、`COLUMNS` | 只在 `tput cols` 兜底分支中由 tput 读取 |
| `PATH` | 查找 git、gh、jj、ps、stty、tput 等外部命令 |

## 3. 终端宽度探测（`src/utils/terminal.ts`）

```js
function probeTerminalWidth() {
  const overrideRaw = process.env.CCSTATUSLINE_WIDTH;
  if (overrideRaw) {
    const override = parsePositiveInteger(overrideRaw);   // parseInt(v,10)，NaN 或 <=0 时为 null
    if (override !== null) return override;
  }
  if (process.platform === "win32") return null;
  let pid = process.pid;
  for (let depth = 0; depth < 8; depth += 1) {
    const parentPid = getParentProcessId(pid);   // sh -c "ps -o ppid= -p <pid>"，trim 后 parsePositiveInteger
    if (parentPid === null) break;
    pid = parentPid;
    const tty = getTTYForProcess(pid);           // sh -c "ps -o tty= -p <pid>"，去掉所有空白；"" "?" "??" 记为 null
    if (tty === null) continue;
    const width = getWidthForTTY(tty);           // 依次尝试，取第一个正整数：
    //   sh -c "stty -F /dev/<tty> size 2>/dev/null | awk '{print $2}'"
    //   sh -c "stty -f /dev/<tty> size 2>/dev/null | awk '{print $2}'"
    //   sh -c "stty size < /dev/<tty> 2>/dev/null | awk '{print $2}'"
    if (width !== null) return width;
  }
  try {
    const width = execSync("tput cols 2>/dev/null", { stdio: ["pipe", "pipe", "ignore"] }).trim();
    return parsePositiveInteger(width);
  } catch {}
  return null;
}
```

- `parsePositiveInteger` 使用 `parseInt(value, 10)`：允许前导空白和尾随非数字，例如 `"120px"` 得 120，`"1e3"` 得 1。
- 在 Claude Code 中：node 的父进程是没有 tty 的 `sh -c`，跳过；再上一级 claude 有 pts，`stty` 得到的列数与 `COLUMNS` 相同。
- 兜底的 `tput cols`（stdin、stdout 都是 pipe）：
  - 未设置 `TERM` 或 TERM 无效时失败，结果为 null。
  - 设置了 TERM：若 `COLUMNS` 是正整数，返回该值；若 `COLUMNS` 无效（如 `abc`、`0`），tput 失败，结果为 null；未设置 `COLUMNS` 时返回 terminfo 的 `cols`（`xterm-256color`、`dumb` 都是 80）。以上均已实测（ncurses 6）。
- 宽度为 null 时，flex 和截断逻辑按“未知宽度”处理（见渲染规格），terminal-width widget 不输出。

Rust 等价实现建议：保持相同的优先级和遍历深度，但不启动子进程。
- 从 `/proc/<pid>/stat` 读取 ppid（第 4 字段）和 `tty_nr`（第 7 字段）。`tty_nr == 0` 等同于 `?`。
- 用 `TIOCGWINSZ` ioctl 读取对应设备的 `ws_col`。设备号映射：major 136–143 对应 `/dev/pts/<minor + (major-136)*256>`，major 4 对应 `/dev/tty<minor>`；也可以读取 `/proc/<pid>/fd/0..2` 中指向该设备的链接。
- `ws_col == 0` 视为失败，继续查找上一级祖先。
- ppid 为 0 时停止。
- 兜底分支很少走到，直接执行 `tput cols` 即可保证与原版一致。

这样可以省掉每次运行约 5 个 shell 子进程。

## 4. 对照工具 `scripts/compare_ccstatusline.py`

用法：

```bash
python3 scripts/compare_ccstatusline.py '<候选命令>' [--original '<原版命令>'] [--cases DIR] [--only 子串]... [--show] [--timeout 秒]
# 原版对原版自检
python3 scripts/compare_ccstatusline.py "node $HOME/.bun/install/global/node_modules/ccstatusline-zh/dist/ccstatusline.js"
```

- 候选命令和原版命令都按 shell 规则拆分，并在末尾追加 `--config <root>/settings.json`。`--original` 默认是 `node ~/.bun/install/global/node_modules/ccstatusline-zh/dist/ccstatusline.js`。
- 每个用例使用一个临时根目录 `<root>`。两个程序**依次**在同一路径下运行，每次运行前清空并重建 `home/`、`work/` 和 `settings.json`，保证输出中的路径完全一致。
- 用例字段：
  - `settings`：对象时以 2 空格 JSON 写入；字符串时原样写入，用于测试损坏的配置；`null` 时不创建配置文件。
  - `stdin`：对象时按 Claude Code 的格式发送（紧凑 JSON 加 `\n`）；字符串时原样发送，用于测试非法输入。
  - `env`：在 `PATH`（运行者的 PATH）和 `HOME=<root>/home` 之上叠加。
  - 所有字符串中的 `$WORK`、`$HOME` 都替换为实际路径。
- `setup`：用 `bash -c` 在 `work/` 下执行，环境与程序相同，另外固定 git 作者、提交者和日期（`2026-01-01T00:00:00+00:00`），使两次运行生成相同的提交哈希。退出码非 0 时，该用例记为 ERROR。
- 宽度约定：用例 `env` 中有 `COLUMNS` 而没有 `CCSTATUSLINE_WIDTH` 时，工具注入 `CCSTATUSLINE_WIDTH=$COLUMNS`，模拟 Claude Code 中“终端宽度等于 COLUMNS”的关系。
- tty 隔离：程序通过 `systemd-run --user --pipe --wait --collect --expand-environment=no -p RuntimeMaxSec=<timeout>` 启动，再用 `/usr/bin/env -i <env>` 执行。这样程序的祖先进程只有 systemd，没有 tty，宽度探测不会读到运行者终端的宽度（直接从终端或 Claude Code 的 Bash 工具运行时，原版会通过祖先进程读到运行者的终端宽度）。
  - 需要 systemd 用户实例，没有时直接报错退出。
  - 程序退出后，同一 unit 中残留的后台子进程（如 git review 缓存刷新）会被 systemd 结束。
- 判定：逐字节比较 stdout 和退出码，stderr 和磁盘文件不比较。
  - `volatile: true` 的用例只打印两边的输出，不计入结果。
  - `--only` 按文件名或 `name` 的子串过滤，可重复。
  - `--show` 对失败的用例打印转义后的 unified diff 和两边的 stderr。转义规则：`\e`、` `、`\\`、其他控制字符写成 `\xNN`。
  - 退出码：有 FAIL 或 ERROR 时为 1，否则为 0。
- 自检结果：原版对原版运行当时全部 485 个用例，PASS 476，VOLATILE 9，FAIL 0，ERROR 0，耗时约 3 分 45 秒。

## 5. 本规格的对照用例

`tests/ccstatusline/cases/09-claude-*-NN.json`，共 26 个：

| 编号 | 覆盖点 |
| --- | --- |
| 01 | 一轮对话后的真实 stdin（含全部新增字段）：model、thinking-effort、output-style、version、session-cost、context-length、context-percentage、tokens-total |
| 02 | 启动时的真实 stdin：`current_usage` 和百分比为 null |
| 03 | `model` 为字符串 |
| 04 | 数字字符串转换（cost、context_window、rate_limits，含前后空白） |
| 05–09 | 非法 JSON、空 stdin、只有空白、schema 不符（model 为数字）、无法转换的数字字符串：退出码 1，stdout 为空 |
| 10 | 配置文件缺失：写入默认配置并渲染默认行 |
| 11、12、16、17 | 配置 JSON 不合法、schema 不合法、`lines: []`、配置不合法加最小 stdin：徽标前缀 |
| 13 | v1 配置迁移后输出 updatemessage |
| 14 | `\x1b[0m` 前缀、NBSP 替换、空行跳过 |
| 15 | 所有行都为空：stdout 为空，退出码 0 |
| 18、19 | updatemessage 输出与 `remaining: 0` |
| 20–25 | 宽度：由 COLUMNS 注入、显式覆盖、无效覆盖（null）、tput 分支、null 宽度不截断、80 列下的 full-minus-40 截断 |
| 26 | vim、worktree、agent、session_name 字段 |

## 6. 覆盖的 src 模块

- `src/ccstatusline.ts`：main、readStdin、renderMultipleLines 的数据准备与输出封装、parseConfigArg、handleHook、handleGitReviewRefresh 的参数部分。
- `src/types/StatusJSON.ts`。
- `src/utils/terminal.ts`：probeTerminalWidth 及其辅助函数，getPackageVersion。
- `src/utils/hook-handler.ts`、`src/utils/skills.ts`：skills 文件路径与写入。
- `src/utils/hooks.ts`：syncWidgetHooks、removeManagedHooks。
- `src/utils/claude-settings.ts`：getClaudeConfigDir、getClaudeJsonPath、loadClaudeSettings(Sync)、saveClaudeSettings，以及分层设置（voice/sandbox）和 remote control 会话文件的定位。安装相关函数（isInstalled、installStatusLine 等）不在范围内。
- `src/utils/config.ts`：只涉及与入口相关的部分，即 initConfigPath、configError、saveSettings 的副作用。加载与迁移细节见 01 号规格。
- `src/utils/renderer.ts`：只涉及 buildConfigWarningBadge。

## 7. 仍不确定的点

- `rate_limits` 的真实形状（订阅账户才有）未实测，只能依据 schema 和原版 `extractUsageDataFromRateLimits`。
- 小于 1 或非整数的 `refreshInterval` 被忽略的具体规则（是 schema 拒绝还是取整）未确认，只实测了 `0.5` 不产生周期刷新。
- 单次运行是否有更长的超时（13 s 以上）未测。
- 由于没有 mock 工具调用，未实测在会话中 `cd` 之后 `cwd` 与进程工作目录是否同步变化。
- 隐藏 vim 指示的设置键名未确认（与渲染无关）。
- stdin 是 TTY 时原版进入 TUI；Rust 版不实现 TUI，这种情况下的行为（例如报错退出）需要另行决定。
- 渲染异常导致“部分 stdout 加退出码 1”的路径依赖 JS 的具体异常点，Rust 实现通常不会出现；如果要求字节一致，需要逐个 widget 核对哪些输入会让原版抛异常。
