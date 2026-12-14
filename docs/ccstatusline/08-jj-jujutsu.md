# 08 Jujutsu 组件与遗漏扫描

本规格覆盖 ccstatusline-zh 2.2.25 中 8 个 Jujutsu（jj）widget、它们共用的 `src/utils/jj.ts`，以及对 bundle 中模块清单之外区域的扫描结果。扫描发现主入口 `src/ccstatusline.ts`（80352-80573 行）没有出现在模块清单里，它的渲染主流程写在第 7 节。

除特别说明外，第 2-5 节的所有结论都用原版和对照用例验证过，jj 命令由假 `jj` 脚本提供（见第 8 节）。真实 jj 0.48.0 也跑过一遍，确认这 6 种模板/参数都能被接受，输出格式与第 2.4 节的描述一致。

## 1. widget 一览

| `type` | 类 | `getDefaultColor()` | 支持 rawValue | 使用 `character` | 调用的 jj 命令（`jj root` 之后） |
| --- | --- | --- | --- | --- | --- |
| `jj-bookmarks` | JjBookmarksWidget | `magenta` | 是 | 是，默认 `🔖`（U+1F516） | `log --no-graph -r heads(::@ & bookmarks()) --template bookmarks` |
| `jj-workspace` | JjWorkspaceWidget | `blue` | 是 | 是，默认 `◆`（U+25C6） | `workspace list --template <模板>` |
| `jj-root-dir` | JjRootDirWidget | `cyan` | 否 | 否 | `root`（第二次） |
| `jj-changes` | JjChangesWidget | `yellow` | 否 | 否 | `diff --stat` |
| `jj-insertions` | JjInsertionsWidget | `green` | 否 | 否 | `diff --stat` |
| `jj-deletions` | JjDeletionsWidget | `red` | 否 | 否 | `diff --stat` |
| `jj-description` | JjDescriptionWidget | `white` | 否 | 否 | `log --no-graph -r @ -T description.first_line()` |
| `jj-revision` | JjRevisionWidget | `green` | 是 | 否（前缀写死） | `log --no-graph -r @ -T change_id.shortest()` |

8 个 widget 的 `supportsColors()` 都返回 `true`。颜色、背景、粗体、padding、分隔符、NBSP 替换等由通用渲染器处理（见其他规格）。widget 的 `render()` 只返回纯文本或 `null`；返回 `null` 时该 widget 不显示。

### 1.1 用到的 widget item 字段

| 字段 | 用途 |
| --- | --- |
| `metadata.hideNoJj` | 只有严格等于字符串 `"true"` 时生效（`item.metadata?.hideNoJj === "true"`）。生效时，原本显示「无 JJ」类提示的分支改为返回 `null`。其他值（`"false"`、`"TRUE"`、缺省）一律视为关闭。 |
| `rawValue` | 只有 `jj-bookmarks`、`jj-workspace`、`jj-revision` 读取，真值时去掉前缀。其他 5 个 widget 忽略。 |
| `character` | 只有 `jj-bookmarks`、`jj-workspace` 读取，通过 `formatSymbolPrefix` 生成前缀。 |

`formatSymbolPrefix`（`src/widgets/shared/symbol-override.tsx`）：

```js
function getSymbol(item, defaultSymbol) {
  return item.character ?? defaultSymbol;
}
function formatSymbolPrefix(item, defaultSymbol) {
  const symbol2 = getSymbol(item, defaultSymbol);
  return symbol2.length > 0 ? `${symbol2} ` : "";
}
```

即：`character` 缺省时用默认符号；`character` 为 `""` 时前缀为空串；否则前缀为 `character + " "`。

### 1.2 用到的 Claude Code stdin 字段

只用来决定 jj 的工作目录：`cwd`、`workspace.current_dir`、`workspace.project_dir`。见 2.1。

### 1.3 预览

`context.isPreview` 只在 TUI 中为真。状态栏命令中恒为 `false`，各 widget 的预览分支可以不实现。

## 2. `src/utils/jj.ts`

### 2.1 工作目录 `resolveGitCwd`（来自 `src/utils/git.ts`）

```js
function resolveGitCwd(context) {
  const candidates = [
    context.data?.cwd,
    context.data?.workspace?.current_dir,
    context.data?.workspace?.project_dir
  ];
  for (const candidate of candidates) {
    if (typeof candidate === "string" && candidate.trim().length > 0) {
      return candidate;
    }
  }
  return;
}
```

- 按顺序取第一个 trim 后非空的字符串，返回的是原字符串（不 trim）。路径前后带空格时会原样作为 cwd，通常导致 spawn 失败。
- 全部不可用时不设置 cwd，子进程继承状态栏进程自己的工作目录。
- `trim()` 使用 JS 空白集合（见 2.5）。

### 2.2 `runJjArgs(args, context, allowEmpty = false)`

```js
function runJjArgs(args, context, allowEmpty = false) {
  try {
    const cwd2 = resolveGitCwd(context);
    const output = execFileSync4("jj", args, {
      encoding: "utf8",
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
      ...cwd2 ? { cwd: cwd2 } : {}
    }).trimEnd();
    return allowEmpty || output.length > 0 ? output : null;
  } catch {
    return null;
  }
}
```

Rust 实现要求：

| 项目 | 原版行为 | Rust 做法 |
| --- | --- | --- |
| 可执行文件 | `jj`，按 `PATH` 查找，不经过 shell | `Command::new("jj")` |
| 参数 | 数组原样传入，不做 shell 引号处理 | 同 |
| 环境变量 | 继承整个进程环境，不增删 | 默认继承 |
| cwd | 2.1 的结果；没有结果时不设置 | 同 |
| stdin | pipe，未写入任何内容即关闭 | `Stdio::null()` 等价（jj 这些子命令不读 stdin） |
| stderr | 丢弃 | `Stdio::null()` |
| 超时 | **没有**。jj 卡住时状态栏也卡住 | 5 秒超时，按失败处理（不与原版一致）。jj 在独立进程组中运行，超时时整个进程组被 SIGKILL 结束 |
| 输出上限 | Node `execFileSync` 默认 `maxBuffer` 为 1024×1024 字节（按原始字节计），stdout 超出即抛错 → 返回 `null`。实测恰好 1 048 576 字节正常，1 048 577 字节失败 | stdout 超过 1 048 576 字节时按失败处理 |
| 失败 | 找不到 `jj`（ENOENT）、cwd 不存在或不是目录、退出码非 0、被信号终止、超出 maxBuffer：全部返回 `null` | 同 |
| 解码 | UTF-8，非法字节替换为 U+FFFD | `String::from_utf8_lossy` |
| 后处理 | `trimEnd()`（JS 空白集合） | 见 2.5 |
| 空结果 | `allowEmpty` 为假且 trimEnd 后为空 → `null`；为真时返回 `""` | 同 |

没有任何缓存：每个 widget 每次渲染都重新执行命令（见第 6 节的调用次数）。也没有读写任何文件或网络。jj 自身的 `log`/`diff` 会对工作副本做快照，可能修改仓库下的 `.jj/`，这是 jj 的副作用，Rust 版调用同样的命令即可，不要加 `--ignore-working-copy`，否则 diff 结果会不同。

### 2.3 `isInsideJjRepo`

```js
function isInsideJjRepo(context) {
  return runJjArgs(["root"], context) !== null;
}
```

### 2.4 `parseDiffStat` / `getJjChangeCounts`

```js
function parseDiffStat(stat2) {
  const insertMatch = /(\d+)\s+insertions?/.exec(stat2);
  const deleteMatch = /(\d+)\s+deletions?/.exec(stat2);
  return {
    insertions: insertMatch?.[1] ? parseInt(insertMatch[1], 10) : 0,
    deletions: deleteMatch?.[1] ? parseInt(deleteMatch[1], 10) : 0
  };
}
function getJjChangeCounts(context) {
  return parseDiffStat(runJjArgs(["diff", "--stat"], context) ?? "");
}
```

- 在**整个** `diff --stat` 输出中找第一个匹配，不限于摘要行。文件名里含 `7 insertions` 时会先匹配到文件行（用例 `08-jj-changes-03`）。
- `\d` 只匹配 ASCII 0-9；`\s+` 是一个或多个 JS 空白（含制表符、换行）。
- 命令失败时按空串解析，结果为 0。
- 由 `jj-insertions`、`jj-deletions` 使用。`jj-changes` 用的是另一套解析（4.4）。

真实 jj 0.48.0 的 `diff --stat` 输出示例（末尾有 `\n`，被 trimEnd 去掉）：

```
f1 | 3 +++
f2 | 1 +
2 files changed, 4 insertions(+), 0 deletions(-)
```

无改动时为 `0 files changed, 0 insertions(+), 0 deletions(-)`；单数为 `1 file changed, 1 insertion(+), 1 deletion(-)`。

### 2.5 JS 空白集合

`trimEnd()`、`trim()`、正则 `\s` 使用同一个集合：U+0009、U+000A、U+000B、U+000C、U+000D、U+0020、U+00A0、U+1680、U+2000-U+200A、U+2028、U+2029、U+202F、U+205F、U+3000、U+FEFF。

Rust 的 `char::is_whitespace` 多了 U+0085，少了 U+FEFF，必须自己写判定函数，不能直接用 `trim_end()`/`split_whitespace()`。

### 2.6 数字

`parseInt(digits, 10)` 后用模板字符串输出。不超过 2^53 时就是十进制整数原样输出（会去掉前导零，例如 `007` → `7`）。更长的数字按 JS double 转字符串（例如 22 位以上会变成 `1e+21` 形式，300 多位会变成 `Infinity`）。实际 diff 不会出现，Rust 版用 `u64` 解析即可；如需完全一致，可复用其他规格里的 JS 数字格式化函数。

## 3. 文本常量

所有空格都是 ASCII 空格，最终输出时由主流程统一替换为 U+00A0（第 7 节）。

| 常量 | 字节内容 |
| --- | --- |
| 书签「无 JJ」 | `🔖 无 JJ`（U+1F516、空格、U+65E0、空格、`JJ`），**不**受 `character` 影响 |
| 书签无内容 | `${prefix}(none)` |
| 工作区「无 JJ」 | `◆ 无 JJ`，**不**受 `character` 影响 |
| 根目录「无 JJ」 | `无 JJ` |
| 变更类「无 JJ」 | `(无 JJ)`（ASCII 括号） |
| 描述「无 JJ」 | `无 JJ` |
| 描述为空 | `(无描述)`（ASCII 括号，U+65E0 U+63CF U+8FF0） |
| 修订前缀 | U+F1FA（UTF-8 `EF 87 BA`）加一个空格 |
| 修订「无 JJ」 | U+F1FA、空格、`no jj`（英文，未本地化） |

## 4. 各 widget 渲染算法

下文 `hide` 表示 `metadata.hideNoJj === "true"`，`repo` 表示 `isInsideJjRepo` 为真。所有 widget 都先执行一次 `jj root`。

### 4.1 `jj-bookmarks`

```js
const prefix = formatSymbolPrefix(item, "🔖");
if (!isInsideJjRepo(context)) return hideNoJj ? null : "🔖 无 JJ";
const bookmarks = this.getJjBookmarks(context);
if (bookmarks) return item.rawValue ? bookmarks : `${prefix}${bookmarks}`;
return hideNoJj ? null : `${prefix}(none)`;
```

`getJjBookmarks`：执行 `jj log --no-graph -r "heads(::@ & bookmarks())" --template bookmarks`（共 6 个参数），输出为 `null` 时返回 `null`；否则 `output.split(/\s+/).filter(Boolean)`，为空数组返回 `null`，否则用 `", "` 连接。

- 无书签分支不看 `rawValue`：`rawValue: true` 时仍输出 `🔖 (none)`。
- 书签名里的 `*`、`@origin`、`??` 等 jj 标记原样保留。
- 多个 head 提交的书签在 jj 输出中直接拼接、没有分隔符，原版也不处理（例如两个提交分别有 `a`、`b` 时得到 `ab`）。Rust 版照搬拆分逻辑即可。

### 4.2 `jj-workspace`

```js
const prefix = formatSymbolPrefix(item, "◆");
if (!isInsideJjRepo(context)) return hideNoJj ? null : "◆ 无 JJ";
const workspace = this.getJjWorkspace(context);
if (workspace) return item.rawValue ? workspace : `${prefix}${workspace}`;
return hideNoJj ? null : "◆ 无 JJ";
```

`getJjWorkspace`：执行 `jj workspace list --template <T>`，`T` 的精确内容为

```
if(target.current_working_copy(), name ++ "<LF>")
```

其中 `<LF>` 是一个真实的换行字节 0x0A（JS 模板字符串里的字面换行，不是反斜杠加 n）。输出为 `null` 时返回 `null`；否则 `output.split(/\r?\n/).map(s => s.trim()).find(Boolean) ?? null`，即第一行 trim 后非空的内容。

### 4.3 `jj-root-dir`

```js
if (!isInsideJjRepo(context)) return hideNoJj ? null : "无 JJ";
const rootDir = runJjArgs(["root"], context);   // 第二次执行 jj root
if (rootDir) return this.getRootDirName(rootDir);
return hideNoJj ? null : "无 JJ";
```

```js
getRootDirName(rootDir) {
  const trimmedRootDir = rootDir.replace(/[\\/]+$/, "");
  const normalizedRootDir = trimmedRootDir.length > 0 ? trimmedRootDir : rootDir;
  const parts = normalizedRootDir.split(/[\\/]/).filter(Boolean);
  const lastPart = parts[parts.length - 1];
  return lastPart && lastPart.length > 0 ? lastPart : normalizedRootDir;
}
```

- 去掉末尾所有 `/` 和 `\`；去完为空（例如 `/`）时用原串。
- 按 `/` 或 `\` 拆分取最后一个非空段；没有非空段时返回 normalized 原串。
- 例：`/srv/code/my-repo///` → `my-repo`；`/` → `/`；`C:\Users\me\proj\` → `proj`。

### 4.4 `jj-changes`

```js
if (!isInsideJjRepo(context)) return hideNoJj ? null : "(无 JJ)";
const changes = this.getJjChanges(context);   // 恒为对象
return `(+${changes.insertions},-${changes.deletions})`;
```

```js
getJjChanges(context) {
  const stat2 = runJjArgs(["diff", "--stat"], context);
  let totalInsertions = 0;
  let totalDeletions = 0;
  if (stat2) {
    const lines = stat2.split(`\n`);
    const summaryLine = lines[lines.length - 1];
    if (summaryLine) {
      const insertMatch = /(\d+) insertion/.exec(summaryLine);
      const deleteMatch = /(\d+) deletion/.exec(summaryLine);
      totalInsertions += insertMatch?.[1] ? parseInt(insertMatch[1], 10) : 0;
      totalDeletions += deleteMatch?.[1] ? parseInt(deleteMatch[1], 10) : 0;
    }
  }
  return { insertions: totalInsertions, deletions: totalDeletions };
}
```

与 2.4 的差别：

- 只看 trimEnd 后按 `\n` 拆分的**最后一行**（`\r` 不处理）。
- 数字与单词之间必须正好一个 ASCII 空格（`12  insertions` 不匹配，得到 0）。
- `diff --stat` 失败或为空时输出 `(+0,-0)`，不会走「无 JJ」分支；`hideNoJj` 对这种情况无效。

### 4.5 `jj-insertions` / `jj-deletions`

```js
if (!isInsideJjRepo(context)) return hideNoJj ? null : "(无 JJ)";
const changes = getJjChangeCounts(context);
return `+${changes.insertions}`;   // jj-deletions: `-${changes.deletions}`
```

`diff --stat` 失败时输出 `+0` / `-0`。

### 4.6 `jj-description`

```js
if (!isInsideJjRepo(context)) return hideNoJj ? null : "无 JJ";
const description = runJjArgs(["log", "--no-graph", "-r", "@", "-T", "description.first_line()"], context, true);
if (description === null) return hideNoJj ? null : "无 JJ";
return description.length > 0 ? description : "(无描述)";
```

- `allowEmpty = true`：空描述得到 `""`，显示 `(无描述)`，此时 `hideNoJj` 不隐藏。
- 只去掉末尾空白，开头空白保留（用例 `08-jj-description-01`）。

### 4.7 `jj-revision`

```js
if (!isInsideJjRepo(context)) return hideNoJj ? null : "\uF1FA no jj";
const changeId = runJjArgs(["log", "--no-graph", "-r", "@", "-T", "change_id.shortest()"], context);
if (changeId) return item.rawValue ? changeId : `\uF1FA ${changeId}`;
return hideNoJj ? null : "\uF1FA no jj";
```

- 前缀固定为 U+F1FA 加空格，`character` 不生效。
- 「无 JJ」分支不看 `rawValue`。
- 真实 jj 中 change id 每次新建仓库都不同，对照用例只能用假 jj。

### 4.8 与渲染无关的方法

`getDescription`、`getDisplayName`、`getCategory`、`getEditorDisplay`、`handleEditorAction`（`toggle-nojj` 切换 `hideNoJj`）、`getCustomKeybinds`、`renderEditor` 只用于 TUI，忽略。

## 5. 输出速查

| widget | 不在仓库 | 不在仓库 + hide | 在仓库、命令成功 | 在仓库、命令失败或为空 | 失败/为空 + hide |
| --- | --- | --- | --- | --- | --- |
| bookmarks | `🔖 无 JJ` | 隐藏 | `prefix + a, b`（rawValue 无前缀） | `prefix + (none)` | 隐藏 |
| workspace | `◆ 无 JJ` | 隐藏 | `prefix + name`（rawValue 无前缀） | `◆ 无 JJ` | 隐藏 |
| root-dir | `无 JJ` | 隐藏 | 最后一段 | `无 JJ`（实际不会发生，第一次 root 已成功） | 隐藏 |
| changes | `(无 JJ)` | 隐藏 | `(+I,-D)` | `(+0,-0)` | `(+0,-0)` |
| insertions | `(无 JJ)` | 隐藏 | `+I` | `+0` | `+0` |
| deletions | `(无 JJ)` | 隐藏 | `-D` | `-0` | `-0` |
| description | `无 JJ` | 隐藏 | 首行 | 失败：`无 JJ`；为空：`(无描述)` | 失败：隐藏；为空：`(无描述)` |
| revision | `U+F1FA no jj` | 隐藏 | `U+F1FA id`（rawValue 无前缀） | `U+F1FA no jj` | 隐藏 |

## 6. 命令调用次数与内存

`preRenderAllWidgets` 对每个 widget 只调用一次 `render()`（已用假 jj 的调用日志确认）。每个 jj widget 依次执行 2 个 jj 进程：`jj root` 和自身命令（jj-root-dir 是两次 `jj root`），全部串行、不缓存。一行放 8 个 jj widget 时会启动 16 个 jj 进程，其中 8 次 `jj root`、3 次 `jj diff --stat`。

Rust 实现建议在一次渲染内按「cwd + 参数列表」缓存 `runJjArgs` 的结果，只保留 trimEnd 后的字符串。同一次渲染中这些命令针对同一个工作副本，输出不变，缓存后最多只需 6 个 jj 进程，输出与原版一致。子进程用 `std::process::Command`（Linux 上走 posix_spawn/vfork 路径，不复制父进程内存）；stdout 读入时以 1 MiB 为上限，超出即停止读取并按失败处理，避免大 diff 带来无界内存。

## 7. 主入口 `src/ccstatusline.ts`（80352-80573 行，未在模块清单中）

bundle 中 `src/ccstatusline.ts` 分成 4 段：71997-71999、80076-80082、80170-80174 三段只有 `init_*()` 调用；80352-80573 是真正的 `main`。

### 7.1 命令行

`main()` 按以下顺序处理：

1. `--internal-refresh-git-review-cache <cwd> <mode> <lockPath>`：出现该参数时，`mode` 为 `metadata` 或 `checks` 且三个参数都存在才调用 `refreshGitReviewCacheFromCli(cwd, { includeChecks: mode === "checks" }, lockPath)`；参数不全时什么都不做。两种情况都直接返回，不读 stdin、不输出。细节见 git-review-cache 规格。
2. `--version`：打印包版本（`getPackageVersion()`）加换行，退出码 0。
3. `--config <path>`：从 argv 中取出路径并移除这两个参数；路径缺失或以 `--` 开头时向 stderr 输出 `--config requires a file path argument`，退出码 1。随后 `initConfigPath(path)`。
4. `--hook`：读取 stdin，交给 `handleHookInput`（`src/utils/hook-handler.ts`），不输出。
5. stdin 不是 TTY：进入状态栏渲染（7.2）。
6. stdin 是 TTY：启动 TUI，不在范围内。

### 7.2 读取与校验输入

- 读完整个 stdin 并按 UTF-8 解码。
- 内容为空或只有空白：stderr 输出 `No input received`，退出码 1，stdout 无输出。
- `JSON.parse` 后用 `StatusJSONSchema.safeParse` 校验。失败时 stderr 输出 `Invalid status JSON format: <zod 错误消息>`，退出码 1。
- `JSON.parse` 抛错，或 `renderMultipleLines` 内任何未捕获异常：stderr 输出 `Error parsing JSON: <错误对象>`，退出码 1。此前已经 `console.log` 的行会保留在 stdout 上。
- Windows 上先执行 `chcp.com 65001`，Linux 不涉及。

stderr 文本 Claude Code 不显示，Rust 版只需保证 stdout 为空和退出码为 1。

### 7.3 `renderMultipleLines(data)`

```js
const settings = await loadSettings();
const configError = getConfigLoadError();
source_default.level = settings.colorLevel;   // chalk 颜色级别
updateColorMap();
```

随后按顺序准备上下文（各函数见对应模块规格）：

| 数据 | 计算条件 |
| --- | --- |
| `tokenMetrics` | 只要 `data.transcript_path` 存在就调用 `getTokenMetrics`，**与是否有相关 widget 无关** |
| `sessionDuration` | 有 `session-clock` widget、stdin 中没有有效 `cost.total_duration_ms`（有限且 ≥ 0 的 number）、且有 `transcript_path` |
| `usageData` | `prefetchUsageDataIfNeeded(lines, data)` |
| `speedMetrics` / `windowedSpeedMetrics` | 有 `output-speed`/`input-speed`/`total-speed` 且有 `transcript_path`；窗口秒数取自各 speed widget |
| `skillsMetrics` | 有 `data.session_id` 就读 `~/.cache/ccstatusline/skills/skills-<session_id>.jsonl`，与是否有 skills widget 无关 |
| `compactionData` | 有 `compaction-counter` widget 时：有 `transcript_path` 则 `getCompactionStats`，否则 `ZERO_COMPACTION_STATS`；没有该 widget 时为 `null` |

```js
const context = {
  data, tokenMetrics, speedMetrics, windowedSpeedMetrics, usageData,
  sessionDuration, skillsMetrics, compactionData,
  terminalWidth: getTerminalWidth(),
  isPreview: false,
  minimalist: settings.minimalistMode,
  gitCacheTtlSeconds: settings.gitCacheTtlSeconds,
  gitReviewNeedsChecks: lines.some((line) => line.some((item) => item.type === "git-ci-status"))
};
const preRenderedLines = preRenderAllWidgets(lines, settings, context);
const preCalculatedMaxWidths = calculateMaxWidthsFromPreRendered(preRenderedLines, settings);
```

逐行输出：

```js
let globalSeparatorIndex = 0;
let globalPowerlineThemeIndex = 0;
let globalPowerlineStartCapIndex = 0;
let configBadgePrepended = false;
for (let i = 0; i < lines.length; i++) {
  const lineItems = lines[i];
  if (lineItems && lineItems.length > 0) {
    const preRenderedWidgets = preRenderedLines[i] ?? [];
    const lineContext = { ...context, lineIndex: i, globalSeparatorIndex,
      globalPowerlineThemeIndex, globalPowerlineStartCapIndex };
    let line = renderStatusLine(lineItems, settings, lineContext, preRenderedWidgets, preCalculatedMaxWidths);
    const strippedLine = getVisibleText(line).trim();
    if (strippedLine.length > 0) {
      if (configError && !configBadgePrepended) {
        line = `${buildConfigWarningBadge(settings.colorLevel)} | ${line}`;
        configBadgePrepended = true;
      }
      let outputLine = line.replace(/ /g, "\u00A0");
      outputLine = "\x1B[0m" + outputLine;
      console.log(outputLine);
      globalSeparatorIndex = advanceGlobalSeparatorIndex(globalSeparatorIndex, lineItems, preRenderedWidgets);
      if (settings.powerline.enabled) {
        globalPowerlineStartCapIndex += countPowerlineStartCapSlots(lineItems, preRenderedWidgets);
      }
      if (settings.powerline.enabled && settings.powerline.continueThemeAcrossLines) {
        globalPowerlineThemeIndex = advanceGlobalPowerlineThemeIndex(globalPowerlineThemeIndex, preRenderedWidgets);
      }
    }
  }
}
if (configError && !configBadgePrepended) {
  console.log("\x1B[0m" + buildConfigWarningBadge(settings.colorLevel).replace(/ /g, "\u00A0"));
}
```

要点：

- 空数组行不渲染；渲染结果去掉 ANSI 后 trim 为空的行不输出，也不推进三个全局下标。
- 每个输出行 = `ESC[0m` + 行内容（所有 U+0020 替换为 U+00A0）+ `\n`。
- 配置加载出错时，徽标加 ` | ` 拼到第一条非空行之前（拼接后一起做 NBSP 替换）；没有非空行时单独输出一行徽标。
- 三个全局下标的计算函数见 7.4。

最后处理 `updatemessage`：

```js
if (settings.updatemessage?.message && settings.updatemessage.message.trim() !== ""
    && settings.updatemessage.remaining && settings.updatemessage.remaining > 0) {
  console.log(settings.updatemessage.message);          // 原样输出，不加 ESC[0m，不替换空格
  const newRemaining = settings.updatemessage.remaining - 1;
  if (newRemaining <= 0) {
    const { updatemessage, ...newSettings } = settings;
    await saveSettings(newSettings);
  } else {
    await saveSettings({ ...settings, updatemessage: { ...settings.updatemessage, remaining: newRemaining } });
  }
}
```

这会改写配置文件，写入格式见 config 规格。

### 7.4 全局下标计算

`advanceGlobalSeparatorIndex`（`src/utils/separator-index.ts`，78252-78290 行，位于 TUI 代码区域中）：

```js
function hasRenderedContent(widgetIndex, preRenderedWidgets) {
  return preRenderedWidgets ? Boolean(preRenderedWidgets[widgetIndex]?.content) : true;
}
function countSeparatorSlots(widgets, preRenderedWidgets) {
  let count = 0;
  let hasPreviousRenderableWidget = false;
  let previousRenderableWidgetMergesWithNext = false;
  for (let i = 0; i < widgets.length; i++) {
    const widget = widgets[i];
    if (!widget) continue;
    if (widget.type === "separator") {
      if (hasPreviousRenderableWidget) previousRenderableWidgetMergesWithNext = false;
      continue;
    }
    if (widget.type === "flex-separator") {
      hasPreviousRenderableWidget = false;
      previousRenderableWidgetMergesWithNext = false;
      continue;
    }
    if (!hasRenderedContent(i, preRenderedWidgets)) continue;
    if (hasPreviousRenderableWidget && !previousRenderableWidgetMergesWithNext) count++;
    hasPreviousRenderableWidget = true;
    previousRenderableWidgetMergesWithNext = Boolean(widget.merge);
  }
  return count;
}
// advanceGlobalSeparatorIndex = currentIndex + countSeparatorSlots(widgets, preRenderedWidgets)
```

`advanceGlobalPowerlineThemeIndex`（`src/utils/powerline-theme-index.ts`，78226-78248 行，同样位于 TUI 代码区域中），`entries` 是 `preRenderedWidgets`（每项含 `widget` 与 `content`）：

```js
function countPowerlineThemeSlots(entries) {
  let previousVisibleWidget = null;
  let slotCount = 0;
  for (const entry of entries) {
    if (entry.widget.type === "separator" || entry.widget.type === "flex-separator") {
      previousVisibleWidget = null;
      continue;
    }
    if (!entry.content) continue;
    if (!previousVisibleWidget?.merge) slotCount++;
    previousVisibleWidget = entry.widget;
  }
  return slotCount;
}
```

`countPowerlineStartCapSlots`（`src/utils/renderer.ts` 58775 行）：跳过 `separator`；遇到 `flex-separator` 时若之前已有渲染内容就记下待定；有内容的 widget 中，第一个令计数为 1，之后每个「前面有待定 flex」的 widget 计数加 1 并清除待定。

```js
function countPowerlineStartCapSlots(widgets, preRenderedWidgets) {
  let pendingFlexAfterRenderedSegment = false;
  let hasRenderedSegment = false;
  let renderedSegmentCount = 0;
  for (let i = 0; i < widgets.length; i++) {
    const widget = widgets[i];
    if (!widget || widget.type === "separator") continue;
    if (widget.type === "flex-separator") {
      if (hasRenderedSegment) pendingFlexAfterRenderedSegment = true;
      continue;
    }
    if (!preRenderedWidgets[i]?.content) continue;
    if (!hasRenderedSegment) {
      hasRenderedSegment = true;
      renderedSegmentCount = 1;
    } else if (pendingFlexAfterRenderedSegment) {
      renderedSegmentCount++;
      pendingFlexAfterRenderedSegment = false;
    }
  }
  return renderedSegmentCount;
}
```

### 7.5 主流程的内存要点

- 原版只要有 `transcript_path` 就把整个 transcript 读入内存解析 token（`readJsonlLines` 一次性读全文件），即使没有任何 token 类 widget。Rust 版可以只在有 widget 需要时才计算并流式解析，输出不变。需要注意 `getTokenMetrics` 是否写缓存文件，由 jsonl 规格确认；若写缓存，跳过计算只影响缓存文件，不影响输出。
- `skillsMetrics` 同理，只在有 `skills` widget 时读取即可。
- 渲染结果按行输出，不必把所有行拼成一个大字符串。

## 8. 遗漏扫描结果

按 `// src/`、`// node_modules/` 段注释核对了 `/tmp/ccsl_modules.txt` 之外的全部区域：

| 行号 | 内容 | 与渲染的关系 |
| --- | --- | --- |
| 1-52931 | zod、chalk、ink、react、ws、yoga、string-width、strip-ansi 等第三方包 | chalk（`source_default`，由 `colorLevel` 设定级别）与 string-width / get-east-asian-width / emoji-regex / strip-ansi 被 `src/utils/ansi.ts`、`src/utils/colors.ts` 用于颜色序列和显示宽度计算，归 ansi/colors 规格；其余是 TUI 或 schema 库 |
| 54747-54969 | react jsx-dev-runtime | 仅 TUI |
| 60831-61890 | ms、debug、has-flag、supports-color、agent-base、https-proxy-agent | `usage-fetch.ts` 在配置了代理时用 `new HttpsProxyAgent(proxyUrl)` 请求用量 API（62221 行），归 usage 规格 |
| 62401-64877 | fdir、tinyglobby、picomatch | `jsonl-blocks.ts` 的 `findMostRecentBlockStartTime` 用 `globSync(<configDir>/projects/**/*.jsonl, { absolute: true, cwd })` 查找 transcript（64923 行），归 jsonl/block 规格 |
| 71670-71996 | pluralize | 仅 TUI（LineSelector） |
| 72004-72237 | ink-gradient、gradient-string | 仅 TUI |
| 73191-73593 | ink-select-input、figures、is-unicode-supported、to-rotated | 仅 TUI |
| 80352-80573 | `src/ccstatusline.ts` 主入口 | **渲染主流程，见第 7 节** |

模块清单中位于 TUI 区域、但被渲染主流程调用的 src 模块：`src/utils/separator-index.ts`、`src/utils/powerline-theme-index.ts`（已写入 7.4）。同区域的 `src/utils/powerline.ts`（字体检测/安装）、`src/utils/color-sanitize.ts`、`src/utils/powerline-settings.ts`、`src/tui/claude-status.ts` 只被 TUI 调用，与渲染无关。

在 jj 模块之外没有其他代码引用 jj widget 或 `runJjArgs`，只有 `widget-manifest.ts` 中的注册项。

## 9. 对照用例

用例位于 `tests/ccstatusline/cases/08-jj-*.json`，共 34 个。

所有用例都在 setup 中生成 `$WORK/bin/jj` 假脚本，并把 `env.PATH` 设为 `$WORK/bin:/usr/bin:/bin`，这样结果不依赖本机是否安装 jj。假脚本：

- 只接受原版的 6 种精确参数列表（包括 workspace 模板中的真实换行），其他参数退出码 99；
- 把 `pwd -P` 和参数追加到 `$WORK/fakejj/calls.log`，可用于核对 cwd 与调用次数；
- 输出 `$WORK/fakejj/<key>` 文件的内容；文件不存在时退出码 1；存在 `<key>.pwd` 时输出当前目录。`key` 为 `root`、`bookmarks`、`workspace`、`diffstat`、`description`、`revision`。

**对照脚本须知**：因为 `env.PATH` 不含 node 所在目录，对照脚本必须先用外层 PATH 解析出 `node` 和 Rust 可执行文件的绝对路径，再用用例的 env 启动它们。

| 用例 | 覆盖点 |
| --- | --- |
| bookmarks-01..05 | 前缀、rawValue、`character` 覆盖与空串、空白拆分、不在仓库、hideNoJj、无书签、命令失败、只含空白的输出 |
| workspace-01..03 | 首个非空行、`\r\n`、rawValue、`character`、不在仓库、命令失败 |
| root-dir-01..08 | 取末段、末尾多斜杠、`/`、反斜杠、hideNoJj、cwd 优先级（cwd 为空白 → current_dir → project_dir）、cwd 不存在 |
| changes-01..09 | 复数/单数摘要、文件名干扰（两种解析的差异）、命令失败、不在仓库、缺字段与末尾空行、多空白、maxBuffer 边界（1 MiB 正常 / 多 1 字节失败） |
| description-01..04 | 首行与 trimEnd、空描述、命令失败、不在仓库 |
| revision-01..03 | U+F1FA 前缀、rawValue、`character` 不生效、不在仓库、空输出 |
| combined-01..02 | 一行内全部 widget 加分隔符、默认颜色、颜色/背景/粗体覆盖、`colorLevel: 1` |

用例输出不依赖时间和网络，`volatile` 均为 `false`。

## 10. 覆盖的 src 模块

- `src/utils/jj.ts`
- `src/widgets/JjBookmarks.ts`
- `src/widgets/JjWorkspace.ts`
- `src/widgets/JjRootDir.ts`
- `src/widgets/JjChanges.ts`
- `src/widgets/JjInsertions.ts`
- `src/widgets/JjDeletions.ts`
- `src/widgets/JjDescription.ts`
- `src/widgets/JjRevision.ts`
- `src/ccstatusline.ts`（主入口，80352-80573 行）
- `src/utils/separator-index.ts`
- `src/utils/powerline-theme-index.ts`
- 引用：`resolveGitCwd`（`src/utils/git.ts`）、`formatSymbolPrefix`（`src/widgets/shared/symbol-override.tsx`）、`countPowerlineStartCapSlots`（`src/utils/renderer.ts`）

## 11. 仍不确定的点

- maxBuffer 边界在 Node 24 下实测（原版 shebang 为 `#!/usr/bin/env node`，当前 `statusLine.command` 为 `ccstatusline-zh`，即用 node 运行）。用 bun 运行原版时上限可能不同，不予考虑。
- 超过 2^53 的行数会按 JS double 格式化，规格只给出推荐做法，没有用例。
- 只验证了 jj 0.48.0。更早版本若不支持 `target.current_working_copy()` 或 `change_id.shortest()`，命令会失败并走「无 JJ」分支，Rust 版只要调用同样的命令就会得到同样结果。
- 用户 jj 配置中设置 `ui.color = "always"` 时，jj 输出会带 ANSI 序列，原版会原样拼进 widget 文本。Rust 版继承环境、调用同样的命令即可保持一致，但没有用例。
- 7.2 中 stderr 的具体文本（zod 错误消息、错误对象的打印格式）没有逐字节规定，Claude Code 不显示 stderr。
