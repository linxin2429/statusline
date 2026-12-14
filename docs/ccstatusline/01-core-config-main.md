# 01 核心：配置、主流程、widget 注册表与 hook

对象：`ccstatusline-zh` 2.2.25，`dist/ccstatusline.js`（bun 打包，`#!/usr/bin/env node`，用 node 运行）。本文覆盖命令行入口、配置加载与迁移、stdin JSON schema、主渲染流程的编排、widget 类型全表、`--hook` 模式，以及 `claude-settings.ts` 中渲染期会用到的 Claude 配置读取。单个 widget 的渲染、渲染器（分隔符、padding、flex、powerline）、颜色、git、transcript 解析、用量 API 由其他规格负责，本文只说明主流程在何时调用它们。

所有字节序列用 `\x1b` 表示 ESC，`NBSP` 表示 U+00A0（UTF-8 `C2 A0`）。

## 1. 命令行入口 `main()`

参数检查顺序固定，均用 `process.argv` 精确匹配（不支持 `--config=path` 写法）：

1. `--internal-refresh-git-review-cache <cwd> <mode> <lockPath>`：git review 缓存的后台刷新子进程入口，见 git review 规格。参数不全或 `mode` 不是 `metadata`/`checks` 时直接返回，退出码 0。
2. argv 任意位置含 `--version`：stdout 打印 `2.2.25\n`，退出码 0。早于 `--config` 解析，所以 `--config --version` 也打印版本。
3. `--config`：取 `indexOf("--config")` 的下一个参数。下一个参数缺失或以 `--` 开头：stderr 打印 `--config requires a file path argument`，退出码 1。否则从 argv 中删除这两个参数，配置路径为 `path.resolve(arg)`（相对进程 cwd）。没有 `--config` 时为 `$HOME/.config/ccstatusline/settings.json`（`os.homedir()`，即 `HOME` 环境变量）。
4. argv 含 `--hook`：进入 hook 模式（第 8 节），不读取 ccstatusline 配置。
5. stdin 不是 TTY：渲染模式。
   - 读入全部 stdin（UTF-8）。读取出错视为无输入。Rust 实现改为报“读取 stdin 失败: <原因>”并以退出码 1 结束（`--hook` 模式相同）。
   - 内容为空或 `trim()` 后为空：stderr `No input received`，退出码 1。
   - `JSON.parse` 失败：stderr `Error parsing JSON: <error>`，退出码 1。
   - `StatusJSONSchema.safeParse` 失败：stderr `Invalid status JSON format: <zod message>`，退出码 1。
   - 通过后调用 `renderMultipleLines(data)`。其中抛出的任何异常同样落到 `Error parsing JSON: ...`，退出码 1（已经 `console.log` 的行仍保留在 stdout）。已知可触发的例子：`rate_limits.*.resets_at` 超出 Date 范围（如 `1e20`）时 `toISOString()` 抛 `RangeError`。
   - 以上失败都发生在加载配置之前，配置文件不会被创建或改写。
6. stdin 是 TTY：TUI（不在范围内）。

stderr 文字不要求逐字节一致；stdout 与退出码必须一致。Claude Code 只读 stdout。

## 2. stdin：`StatusJSONSchema`

顶层是 `z.looseObject`：未声明的顶层键原样保留。嵌套对象是普通 `z.object`：未声明的嵌套键被丢弃（widget 读不到）。`optional()` 只允许缺省，不允许 `null`；只有标了 nullable 的字段允许 `null`。任一字段类型不符即整体失败（退出码 1）。

```js
var CoercedNumberSchema = z.preprocess((value) => {
  if (typeof value !== "string") return value;
  const trimmed = value.trim();
  if (trimmed.length === 0) return value;
  const parsed = Number(trimmed);
  return Number.isFinite(parsed) ? parsed : value;
}, z.number());
```

`CoercedNumber`（下文记作 N）：数字原样；字符串按 JS `trim()`（含 NBSP、U+FEFF、各种 Unicode 空白与行终止符）后用 JS `Number()` 解析，结果有限时替换为数字，否则保持字符串从而校验失败。JS `Number()` 的要点：接受 `+3`、`.5`、`5.`、`1e3`、`0x10`、`0o7`、`0b11`（前缀不允许带符号，`-0x10` 为 NaN）；拒绝 `1_0`、`Infinity`（非有限）；空串在 trim 判断时已原样返回。布尔值、`null`（非 nullable 处）、JSON 中溢出为 `Infinity` 的数字（如 `1e400`）都会失败。

| 字段 | 类型 |
| --- | --- |
| `hook_event_name` | string? |
| `session_id` | string? |
| `transcript_path` | string? |
| `cwd` | string? |
| `model` | string，或 `{ id?: string, display_name?: string }`；不可为 null |
| `workspace` | `{ current_dir?: string, project_dir?: string }`? |
| `version` | string? |
| `output_style` | `{ name?: string }`? |
| `effort` | `{ level?: string \| null }`，整体可为 null |
| `cost` | `{ total_cost_usd?: N, total_duration_ms?: N, total_api_duration_ms?: N, total_lines_added?: N, total_lines_removed?: N }`?，不可为 null |
| `context_window` | 可为 null；`{ context_window_size?: N\|null, total_input_tokens?: N\|null, total_output_tokens?: N\|null, current_usage?: (N \| { input_tokens?: N, output_tokens?: N, cache_creation_input_tokens?: N, cache_read_input_tokens?: N }) \| null, used_percentage?: N\|null, remaining_percentage?: N\|null }` |
| `vim` | `{ mode?: string }`，可为 null |
| `worktree` | `{ name?, path?, branch?, original_cwd?, original_branch?: string }`，可为 null |
| `rate_limits` | 可为 null；`{ five_hour?: P, seven_day?: P, seven_day_sonnet?: P\|null, seven_day_opus?: P\|null }`，其中 `P = { used_percentage?: N\|null, resets_at?: N\|null }`（`five_hour`/`seven_day` 本身不可为 null） |

主流程直接使用的字段：`transcript_path`（为真值时才解析 transcript）、`session_id`（为真值时读技能记录）、`cost.total_duration_ms`、`rate_limits`。其余字段由各 widget 读取。

## 3. ccstatusline 配置 schema（`SettingsSchema`，v3）

`CURRENT_VERSION = 3`。所有对象都是普通 `z.object`：未知键丢弃；`.default(x)` 只在键缺省（undefined）时生效，`null` 视为类型错误。

| 键 | 类型与约束 | 默认 |
| --- | --- | --- |
| `version` | number | `3` |
| `lines` | `WidgetItem[][]`，外层 `min(1)`（内层可为空数组） | 见下 |
| `flexMode` | `"full" \| "full-minus-40" \| "full-until-compact"` | `"full-minus-40"` |
| `compactThreshold` | number，1 ≤ x ≤ 99（可为小数） | `60` |
| `colorLevel` | 字面量 `0 \| 1 \| 2 \| 3` | `2` |
| `defaultSeparator` | string? | 无 |
| `defaultPadding` | string? | 无 |
| `defaultPaddingSide` | `"both" \| "left" \| "right"` | `"both"` |
| `inheritSeparatorColors` | boolean | `false` |
| `overrideBackgroundColor` | string? | 无 |
| `overrideForegroundColor` | string? | 无 |
| `globalBold` | boolean | `false` |
| `gitCacheTtlSeconds` | number，0 ≤ x ≤ 60 | `5` |
| `minimalistMode` | boolean | `false` |
| `powerline` | `PowerlineConfig` | 整个对象缺省时为下表全部默认值 |
| `updatemessage` | `{ message?: string\|null, remaining?: number\|null }`? | 无 |
| `installation` | 判别联合（见下）? | 无 |

默认 `lines`：

```json
[
  [
    {"id": "1", "type": "model", "color": "cyan"},
    {"id": "2", "type": "separator"},
    {"id": "3", "type": "context-length", "color": "brightBlack"},
    {"id": "4", "type": "separator"},
    {"id": "5", "type": "git-branch", "color": "magenta"},
    {"id": "6", "type": "separator"},
    {"id": "7", "type": "git-changes", "color": "yellow"}
  ],
  [],
  []
]
```

`PowerlineConfig`（`powerline: {}` 时各字段分别取默认）：

| 键 | 类型 | 默认 |
| --- | --- | --- |
| `enabled` | boolean | `false` |
| `separators` | string[] | `["\u{E0B0}"]`（Nerd Font 右三角，UTF-8 `EE 82 B0`，不是空串） |
| `separatorInvertBackground` | boolean[] | `[false]` |
| `startCaps` | string[] | `[]` |
| `endCaps` | string[] | `[]` |
| `theme` | string? | 无 |
| `autoAlign` | boolean | `false` |
| `continueThemeAcrossLines` | boolean | `false` |

`installation`（只被安装器/TUI 使用，但校验失败会让整个配置无效）：按 `method` 判别——`{"method":"auto-update","packageManager":"npm"|"bun"}`；`{"method":"pinned","installedVersion"?:string}`；`{"method":"self-managed","packageManager":"npm"|"bun"|"unknown"=默认"unknown"}`；`{"method":"unknown","packageManager":同上}`。`method` 不在这四个值内即校验失败。

### 3.1 WidgetItem 通用字段（`WidgetItemSchema`）

| 键 | 类型 | 用途（渲染期） |
| --- | --- | --- |
| `id` | string，必填 | 只作标识，渲染不使用 |
| `type` | string，必填 | widget 类型 id（第 6 节）；未知类型渲染为空串 |
| `color` | string? | 前景色；缺省用 widget 的 `getDefaultColor()`（separator 缺省 `"gray"`，该名不在颜色表中，等于无色） |
| `backgroundColor` | string? | 背景色 |
| `bold` | boolean? | 加粗（或 `settings.globalBold`） |
| `dim` | `boolean \| "parens"`? | `true` 整段 `\x1b[2m`；`"parens"` 只暗化 `(...)` 片段 |
| `character` | string? | separator 的字符；部分 widget 的符号覆盖 |
| `rawValue` | boolean? | widget 只输出值、不带标签；`minimalistMode` 时强制为 true |
| `customText` | string? | custom-text |
| `customSymbol` | string? | custom-symbol |
| `commandPath` | string? | custom-command |
| `maxWidth` | number? | custom-command 截断及部分 widget 的 `applyMaxWidth` |
| `preserveColors` | boolean? | custom-command 保留命令自带的 ANSI |
| `timeout` | number? | custom-command 超时（默认 1000ms） |
| `merge` | `boolean \| "no-padding"`? | 与下一个 widget 合并（渲染器） |
| `hide` | boolean? | 仅存在于 schema，渲染代码中没有任何读取，无效果 |
| `excludeFromAutoAlign` | boolean? | powerline autoAlign 时不参与列宽计算 |
| `metadata` | `Record<string,string>`? | 各 widget 的选项；值必须是字符串（数字/布尔值会让整个配置无效）。布尔类开关统一用 `metadata[key] === "true"` 判断 |

### 3.2 v1 配置 schema（`SettingsSchema_v1`）

只在配置对象没有 `version` 键时使用，字段全部 optional：`lines: WidgetItem[][]`（item 仍需 `id`/`type` 字符串）、`flexMode`、`compactThreshold: number`（无范围限制）、`colorLevel: 0..3`、`defaultSeparator`、`defaultPadding`、`inheritSeparatorColors`、`overrideBackgroundColor`、`overrideForegroundColor`、`globalBold`。根值必须是对象（数组、`null`、字符串都会失败）。

## 4. 配置加载 `loadSettings()`

```mermaid
flowchart TD
    A[配置路径] --> B{文件存在}
    B -- 否 --> W[写入默认配置并返回默认值]
    B -- 是 --> R[读取 UTF-8 文本]
    R -- 读失败 --> E3[默认值 + 错误 could not be read]
    R --> P{JSON.parse}
    P -- 失败 --> E1[默认值 + 错误 not valid JSON]
    P --> V{根是非 null 对象且含 version 键}
    V -- 否 --> V1{v1 schema 通过}
    V1 -- 否 --> E2[默认值 + 错误 not in a valid format]
    V1 -- 是 --> M[migrateConfig 到 3]
    V -- 是 --> N{detectVersion < 3}
    N -- 是 --> M
    N -- 否 --> S
    M --> S{SettingsSchema 通过}
    S -- 否 --> E2
    S -- 是 --> X{发生过迁移}
    X -- 是 --> WR[原子写回迁移后的原始对象]
    X -- 否 --> OK
    WR -- 写失败 --> E3
    WR --> OK[返回 zod 结果, lines 做 legacy 类型替换]
```

要点：

- 文件不存在：`SettingsSchema.parse({})` 的结果按 §4.3 格式写入配置路径（自动 `mkdir -p` 父目录），stderr `Default settings written to <path>`。写入失败只打印 `Failed to write default settings: ...`，仍返回默认值，且**不算加载错误**（无徽标）。
- 加载错误（`lastLoadError` 非 null）的三种情况都返回内存默认值，文件保持不变，渲染时显示配置错误徽标（§5.3）。错误配置中的 `colorLevel` 等一律不生效。
- 读取用 `readFile(utf-8)`，不剥离 BOM：带 BOM 的文件 `JSON.parse` 失败，走 invalid JSON 分支。非法 UTF-8 字节不报错，逐个替换为 U+FFFD（与 Rust `String::from_utf8_lossy` 一致，见 10 §2.1）。路径是目录时读失败（EISDIR），走 could not be read 分支。
- 迁移后写回失败（目录不可写、临时文件名超长等）同样落入外层 `catch`：返回内存默认值并记为 could not be read，显示徽标，不输出迁移生成的 updatemessage（用例 `10-gaps-07`）。
- 返回值是 zod 解析结果（已填默认值、已丢弃未知键），再把每个 item 的 `type` 经 `LEGACY_WIDGET_TYPE_ALIASES = { "git-pr": "git-review" }` 替换。

### 4.1 迁移（`migrations.ts`）

```js
function detectVersion(data) {
  if (!isRecord(data)) return 1;
  if (typeof data.version === "number") return data.version;
  return 1;
}
// migrateConfig: currentVersion = detectVersion(data); migrated = {...data};
// while (currentVersion < target) { m = migrations.find(m => m.fromVersion === currentVersion);
//   if (!m) break; migrated = m.migrate(migrated); currentVersion = m.toVersion; }
```

- 是否迁移的判定：无 `version` 键 → v1 校验后迁移；有 `version` 键 → `detectVersion(raw) < 3` 才迁移。注意 `version` 为非数字（如字符串 `"3"`、`null`）时 detectVersion 返回 1，会**跳过 v1 校验**直接从 v1 迁移。
- `version` 为 0、负数、2.5 等找不到对应迁移：循环立即结束，数据不变，但仍标记为"已迁移"，于是文件被按 §4.3 格式重写（保留原始键序和未知键），不产生 updatemessage。
- v1 → v2：新对象只包含：
  - `lines`：仅当原 `lines` 是数组。逐个保留数组类型的行（非数组行丢弃）；若 `defaultSeparator` 为真值（非空字符串），先删掉 `type === "separator"` 的对象 item；然后只保留"是非 null 非数组对象且 `type` 为字符串"的 item，展开原 item 的全部键并把 `id` 换成新的随机 UUID v4（`generateGuid`，`Math.random`）。
  - 按 `V1_FIELD_RULES` 复制类型正确的字段：`flexMode`(string)、`compactThreshold`(number)、`colorLevel`(number)、`defaultSeparator`(string)、`defaultPadding`(string)、`inheritSeparatorColors`(boolean)、`overrideBackgroundColor`(string)、`overrideForegroundColor`(string)、`globalBold`(boolean)。其他键（`powerline`、`minimalistMode` 等）全部丢弃。
  - `version: 2`，`updatemessage: { message: "ccstatusline updated to v2.0.0, launch tui to use new settings", remaining: 12 }`。
- v2 → v3：`{ ...data, version: 3, updatemessage: { message: "ccstatusline updated to v2.0.2, 5hr block timer widget added", remaining: 12 } }`（覆盖已有 updatemessage）。
- 因此任何真正经过 v2→v3 的迁移，最终 updatemessage 都是 `ccstatusline updated to v2.0.2, 5hr block timer widget added`/12；同一次渲染随后打印它并把 remaining 写成 11（§5.4），最终文件是 zod 规范化后的内容。
- 迁移后 `SettingsSchema` 校验失败：走 E2 分支，文件不写。
- widget id 不参与渲染，随机 UUID 不影响 stdout。

### 4.2 原子写 `writeSettingsJson`

1. `mkdir -p` 配置目录（`dirname(settingsPath)`）。
2. 若配置路径是符号链接：目标为 `realpath`（链接悬空时为 `resolve(dirname(link), readlink(link))`），临时文件放在目标所在目录；否则目标就是配置路径。
3. 写临时文件 `<目标basename>.<pid>.<Date.now()>.tmp`，再 `rename` 到目标；失败时删除临时文件并抛出。

### 4.3 写出格式

`JSON.stringify(obj, null, 2)`，2 空格缩进，**结尾无换行**，非 ASCII 原样输出，值为 undefined 的键省略。数字按 JS 规则序列化（整数无小数点，`1e21` 写作 `1e+21`）。

- 写回 zod 结果时（默认配置、updatemessage 递减）键序为 schema 顺序：`version, lines, flexMode, compactThreshold, colorLevel, defaultSeparator, defaultPadding, defaultPaddingSide, inheritSeparatorColors, overrideBackgroundColor, overrideForegroundColor, globalBold, gitCacheTtlSeconds, minimalistMode, powerline, updatemessage, installation`；item 内 `id, type, color, backgroundColor, bold, dim, character, rawValue, customText, customSymbol, commandPath, maxWidth, preserveColors, timeout, merge, hide, excludeFromAutoAlign, metadata`；powerline 内 `enabled, separators, separatorInvertBackground, startCaps, endCaps, theme, autoAlign, continueThemeAcrossLines`；updatemessage 内 `message, remaining`。`metadata` 保持输入键序（JS 对象规则：整数形式的键按数值升序排在前面）。
- 迁移写回的是迁移后的原始对象（未经 zod），保留原键序与未知键。

## 5. 渲染主流程 `renderMultipleLines(data)`

### 5.1 数据准备（按此顺序，前一步的副作用先发生）

1. `settings = loadSettings()`，记录 `configError`。
2. 颜色：chalk 的 `level = settings.colorLevel`；颜色级别字符串 `getColorLevelString`：0、1 → `"ansi16"`，2 → `"ansi256"`，3 → `"truecolor"`。`colorLevel 0` 时命名颜色（`red`、`bgBlue` 等走 chalk 的）不产生任何序列，但 `ansi256:N`、`hex:RRGGBB` 和渐变仍直接输出序列（颜色规格详述）。`NO_COLOR`、`FORCE_COLOR`、`TERM` 不影响输出。
3. `tokenMetrics`：`data.transcript_path` 为真值时 `getTokenMetrics(path)`（不论是否有 token 类 widget；纯读取，无副作用）。消费者：tokens-input/output/cached/total、cache-hit-rate/read/write（经 cache-metrics）、context-length、context-percentage-usable、context-bar，以及 `calculateContextPercentageMetrics`（context-percentage、flexMode `full-until-compact`）在 stdin 无 `used_percentage` 时。Rust 可在首次需要时再计算。
4. `sessionDuration`：存在 `session-clock` item、且 `cost.total_duration_ms` 不是"有限且 ≥ 0 的数"、且 `transcript_path` 为真值时 `getSessionDuration(path)`，否则 null。
5. `usageData = prefetchUsageDataIfNeeded(lines, data)`（§5.5）。
6. 速度：存在 `input-speed`/`output-speed`/`total-speed` 且 `transcript_path` 为真值时 `getSpeedMetricsCollection(path, { includeSubagents: true, windowSeconds })`。`windowSeconds` 是这些 item 中 `metadata.windowSeconds` 的集合（插入顺序去重）：值缺省/空串为 0；`parseInt(v, 10)` 非有限为 0；`Math.trunc` 后夹到 [0, 120]；只收集 > 0 的值。结果拆为 `speedMetrics`（`sessionAverage`）与 `windowedSpeedMetrics`。
7. `skillsMetrics`：`data.session_id` 为真值时 `getSkillsMetrics(session_id)`（§8.2），否则 null。
8. `compactionData`：存在 `compaction-counter` item 时，有 `transcript_path` 则 `getCompactionStats(path)`，否则 `{count: 0, byTrigger: {auto: 0, manual: 0, unknown: 0}, tokensReclaimed: 0}`；没有该 item 时 null。
9. 构造 `context`：`{ data, tokenMetrics, speedMetrics, windowedSpeedMetrics, usageData, sessionDuration, skillsMetrics, compactionData, terminalWidth: getTerminalWidth(), isPreview: false, minimalist: settings.minimalistMode, gitCacheTtlSeconds: settings.gitCacheTtlSeconds, gitReviewNeedsChecks: 存在 git-ci-status item }`。

以上"存在某 item"都按 `item.type`（已做 legacy 替换）在所有行中查找。

### 5.2 终端宽度 `getTerminalWidth()`

每次渲染探测一次放进 context（渲染器在 `context.terminalWidth` 为 null 时会再次探测）。顺序：

1. 环境变量 `CCSTATUSLINE_WIDTH` 非空且 `parseInt(v, 10)` 为正整数（`"90abc"` → 90）→ 用它。
2. 非 Windows：从当前 pid 起最多向上 8 层：`/bin/sh -c "ps -o ppid= -p <pid>"` 取父 pid（解析失败则停止）；`ps -o tty= -p <ppid>` 去掉全部空白，为空、`?`、`??` 时继续上一层；否则依次尝试 `stty -F /dev/<tty> size`、`stty -f /dev/<tty> size`、`stty size < /dev/<tty>`（各自追加 `2>/dev/null | awk '{print $2}'`），第一个解析为正整数的结果即宽度。
3. `tput cols 2>/dev/null`（stdin 为管道、stderr 忽略）的正整数结果。
4. 否则 null。

`COLUMNS` 环境变量不起作用（只可能经 `tput` 间接生效，但第 2 步通常已命中祖先进程的真实 TTY）。**对照用例必须设置 `CCSTATUSLINE_WIDTH`**，否则结果取决于运行者的终端。

### 5.3 逐行输出

```js
const preRenderedLines = preRenderAllWidgets(lines, settings, context);
const preCalculatedMaxWidths = calculateMaxWidthsFromPreRendered(preRenderedLines, settings);
let globalSeparatorIndex = 0, globalPowerlineThemeIndex = 0, globalPowerlineStartCapIndex = 0;
let configBadgePrepended = false;
for (let i = 0; i < lines.length; i++) {
  const lineItems = lines[i];
  if (lineItems && lineItems.length > 0) {
    const preRenderedWidgets = preRenderedLines[i] ?? [];
    const lineContext = { ...context, lineIndex: i, globalSeparatorIndex, globalPowerlineThemeIndex, globalPowerlineStartCapIndex };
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
      globalSeparatorIndex = advanceGlobalSeparatorIndex(globalSeparatorIndex, lineItems, preRenderedWidgets);
      if (settings.powerline.enabled)
        globalPowerlineStartCapIndex += countPowerlineStartCapSlots(lineItems, preRenderedWidgets);
      if (settings.powerline.enabled && settings.powerline.continueThemeAcrossLines)
        globalPowerlineThemeIndex = advanceGlobalPowerlineThemeIndex(globalPowerlineThemeIndex, preRenderedWidgets);
    }
  }
}
if (configError && !configBadgePrepended)
  console.log("\x1B[0m" + buildConfigWarningBadge(settings.colorLevel).replace(/ /g, " "));
```

- `preRenderAllWidgets`：对每个 item，`separator`/`flex-separator` 记为空内容；未知类型记为空内容；其他调用 `widget.render(effectiveItem, context, settings) ?? ""`，其中 `minimalistMode` 为 true 时 `effectiveItem = { ...item, rawValue: true }`（覆盖显式的 `rawValue: false`）。`plainLength = getVisibleWidth(text)`。`calculateMaxWidthsFromPreRendered`、`renderStatusLine` 见渲染器规格。
- 空数组行直接跳过。渲染结果去掉 ANSI/OSC 序列（`getVisibleText`）后按 JS `trim()` 为空的行不输出，也不推进三个全局索引。
- 输出行：把行内**所有** U+0020 替换为 NBSP（包括 widget 文本、分隔符、flex 填充、徽标中的空格；制表符等其他空白不变），前面加 `\x1b[0m`，结尾 `\n`。
- 三个全局索引（只在行被输出后推进）：
  - `countSeparatorSlots`：遍历 item；`separator` 时若之前有可渲染 widget 则把"前一个合并"标志清零；`flex-separator` 清零"之前有 widget"和"合并"标志；内容为空的 item 跳过；否则若之前有 widget 且前一个不合并则计数 +1；然后置"之前有 widget"，"合并"标志取 `Boolean(item.merge)`。
  - `countPowerlineStartCapSlots`：忽略 `separator`；遇到 `flex-separator` 且之前已有渲染内容时挂起一个"flex 之后"标志；第一个有内容的 item 计 1，之后每当"flex 之后"标志挂起时遇到有内容的 item 再 +1 并清除标志。
  - `countPowerlineThemeSlots`：`separator`/`flex-separator` 把"前一个可见 widget"清空；内容为空的跳过；若前一个可见 widget 没有 `merge`（为假值）则 +1；更新前一个可见 widget。
- 配置错误徽标：`applyColors("⚠ invalid config", "red", undefined, false, level)`。由于出错时 settings 必为默认值（colorLevel 2），实际字节恒为 `\x1b[38;5;160m⚠ invalid config\x1b[39m`（`⚠` 为 U+26A0）。徽标加在第一条输出行前，再接 `" | "`，然后整行做 NBSP 替换。若没有任何行被输出，最后单独输出一行 `\x1b[0m` + 徽标（空格同样替换为 NBSP）；用默认配置时默认第一行总有内容，此分支实际不可达。

### 5.4 updatemessage

全部状态行输出之后：

```js
if (settings.updatemessage?.message && settings.updatemessage.message.trim() !== ""
    && settings.updatemessage.remaining && settings.updatemessage.remaining > 0) {
  console.log(settings.updatemessage.message);
  const newRemaining = settings.updatemessage.remaining - 1;
  if (newRemaining <= 0) { const { updatemessage, ...newSettings } = settings; await saveSettings(newSettings); }
  else await saveSettings({ ...settings, updatemessage: { ...settings.updatemessage, remaining: newRemaining } });
}
```

- 原样打印 message + `\n`：不加 `\x1b[0m`、不做 NBSP 替换、多行原样输出。
- remaining 按 JS 浮点算术递减（1.5 → 0.5 继续显示，下一次 -0.5 删除）。
- `saveSettings(s)`：以 `{ ...s, version: 3 }` 按 §4.2/§4.3 写回配置（即 zod 规范化后的全部字段，包括已替换的 legacy 类型、已填的默认值，未知键消失）；然后 `syncWidgetHooks(s)`，其任何异常被吞掉（§7）。
- 写回配置本身失败时异常**不被吞掉**：它沿 `renderMultipleLines` 抛到 `main` 的 `catch`，stderr 打印 `Error parsing JSON: ...`，退出码 1；此时状态行和 message 已经输出，hook 同步不执行（用例 `10-gaps-06`）。
- 配置错误时 settings 是默认值，没有 updatemessage，不会写文件。

### 5.5 用量预取 `prefetchUsageDataIfNeeded`（细节见用量规格）

只在存在以下类型的 item 时执行，否则 `usageData = null`：`session-usage, weekly-usage, weekly-sonnet-usage, weekly-opus-usage, block-timer, reset-timer, weekly-reset-timer, extra-usage-utilization, extra-usage-remaining, extra-usage-used`。

1. 从 `data.rate_limits` 提取：`sessionUsage = five_hour.used_percentage ?? undefined`，`sessionResetAt = ISO(five_hour.resets_at)`，`weeklyUsage/weeklyResetAt` 同理取 `seven_day`；`seven_day_sonnet === null` 时 `weeklySonnetUsage = 0`，否则取其 `used_percentage ?? undefined`，`weeklySonnetResetAt = ISO(seven_day_sonnet?.resets_at)`；opus 同理。`ISO(s)`：null/undefined/非有限为 undefined，否则 `new Date(s * 1000).toISOString()`（毫秒截断，形如 `2030-01-01T00:00:00.000Z`；超范围抛 RangeError → 退出码 1）。`rate_limits` 为空或提取结果全为 undefined 时为 null。
2. 需求字段：`session-usage→sessionUsage`，`weekly-usage→weeklyUsage`，`weekly-sonnet-usage→weeklySonnetUsage`，`weekly-opus-usage→weeklyOpusUsage`，`block-timer`/`reset-timer→sessionResetAt`（suppressFetchError），`weekly-reset-timer→weeklyResetAt`（suppressFetchError），`extra-usage-utilization→extraUsageEnabled, extraUsageUtilization`，`extra-usage-remaining→extraUsageEnabled, extraUsageLimit, extraUsageUsed`，`extra-usage-used→extraUsageEnabled, extraUsageUsed`。另外 `metadata.cursor === "true"` 时：`session-usage→sessionResetAt`，`weekly-usage→weeklyResetAt`，`weekly-sonnet-usage→weeklySonnetResetAt`（有 `weeklyResetAt` 也算满足），`weekly-opus-usage→weeklyOpusResetAt`（同上）。
3. 全部需求已由 rate_limits 满足（字段 `!== undefined`）→ 直接返回 rate_limits 数据，不访问 API/缓存。
4. 否则 `fetchUsageData({ requiredFields: 缺失字段列表 })`。若返回 `error` 且缺失的需求全部是 suppressFetchError 的 → 返回 rate_limits 数据（可能为 null）。否则合并：API 的已定义字段被 rate_limits 的已定义字段覆盖，再附上 API 的 `error`。

## 6. widget 类型全表

`getWidget(type)` 先把 `git-pr` 解析为 `git-review`，再查注册表；查不到返回 null（渲染为空）。布局类型 `separator`、`flex-separator` 不在注册表中，由渲染器处理。默认颜色名在 `colorLevel 2` 下的序列见颜色规格；`gray` 不在颜色表，效果为无色。

| type | 类 | 源模块 | 默认颜色 |
| --- | --- | --- | --- |
| `model` | ModelWidget | src/widgets/Model.ts | cyan |
| `output-style` | OutputStyleWidget | src/widgets/OutputStyle.ts | cyan |
| `git-branch` | GitBranchWidget | src/widgets/GitBranch.ts | magenta |
| `git-changes` | GitChangesWidget | src/widgets/GitChanges.ts | yellow |
| `git-insertions` | GitInsertionsWidget | src/widgets/GitInsertions.ts | green |
| `git-deletions` | GitDeletionsWidget | src/widgets/GitDeletions.ts | red |
| `git-staged-files` | GitStagedFilesWidget | src/widgets/GitStagedFiles.ts | green |
| `git-unstaged-files` | GitUnstagedFilesWidget | src/widgets/GitUnstagedFiles.ts | yellow |
| `git-untracked-files` | GitUntrackedFilesWidget | src/widgets/GitUntrackedFiles.ts | red |
| `git-clean-status` | GitCleanStatusWidget | src/widgets/GitCleanStatus.ts | green |
| `git-root-dir` | GitRootDirWidget | src/widgets/GitRootDir.ts | cyan |
| `git-review`（别名 `git-pr`） | GitPrWidget | src/widgets/GitPr.ts | cyan |
| `git-ci-status` | GitCiStatusWidget | src/widgets/GitCiStatus.ts | green |
| `git-worktree` | GitWorktreeWidget | src/widgets/GitWorktree.ts | blue |
| `git-status` | GitStatusWidget | src/widgets/GitStatus.ts | yellow |
| `git-staged` | GitStagedWidget | src/widgets/GitStaged.ts | green |
| `git-unstaged` | GitUnstagedWidget | src/widgets/GitUnstaged.ts | yellow |
| `git-untracked` | GitUntrackedWidget | src/widgets/GitUntracked.ts | red |
| `git-ahead-behind` | GitAheadBehindWidget | src/widgets/GitAheadBehind.ts | cyan |
| `git-conflicts` | GitConflictsWidget | src/widgets/GitConflicts.ts | red |
| `git-sha` | GitShaWidget | src/widgets/GitSha.ts | gray |
| `git-origin-owner` | GitOriginOwnerWidget | src/widgets/GitOriginOwner.ts | cyan |
| `git-origin-repo` | GitOriginRepoWidget | src/widgets/GitOriginRepo.ts | cyan |
| `git-origin-owner-repo` | GitOriginOwnerRepoWidget | src/widgets/GitOriginOwnerRepo.ts | cyan |
| `git-upstream-owner` | GitUpstreamOwnerWidget | src/widgets/GitUpstreamOwner.ts | magenta |
| `git-upstream-repo` | GitUpstreamRepoWidget | src/widgets/GitUpstreamRepo.ts | magenta |
| `git-upstream-owner-repo` | GitUpstreamOwnerRepoWidget | src/widgets/GitUpstreamOwnerRepo.ts | magenta |
| `git-is-fork` | GitIsForkWidget | src/widgets/GitIsFork.ts | yellow |
| `jj-bookmarks` | JjBookmarksWidget | src/widgets/JjBookmarks.ts | magenta |
| `jj-workspace` | JjWorkspaceWidget | src/widgets/JjWorkspace.ts | blue |
| `jj-root-dir` | JjRootDirWidget | src/widgets/JjRootDir.ts | cyan |
| `jj-changes` | JjChangesWidget | src/widgets/JjChanges.ts | yellow |
| `jj-insertions` | JjInsertionsWidget | src/widgets/JjInsertions.ts | green |
| `jj-deletions` | JjDeletionsWidget | src/widgets/JjDeletions.ts | red |
| `jj-description` | JjDescriptionWidget | src/widgets/JjDescription.ts | white |
| `jj-revision` | JjRevisionWidget | src/widgets/JjRevision.ts | green |
| `current-working-dir` | CurrentWorkingDirWidget | src/widgets/CurrentWorkingDir.tsx | blue |
| `tokens-input` | TokensInputWidget | src/widgets/TokensInput.ts | blue |
| `tokens-output` | TokensOutputWidget | src/widgets/TokensOutput.ts | white |
| `tokens-cached` | TokensCachedWidget | src/widgets/TokensCached.ts | cyan |
| `tokens-total` | TokensTotalWidget | src/widgets/TokensTotal.ts | cyan |
| `cache-hit-rate` | CacheHitRateWidget | src/widgets/CacheHitRate.ts | green |
| `cache-read` | CacheReadWidget | src/widgets/CacheRead.ts | green |
| `cache-write` | CacheWriteWidget | src/widgets/CacheWrite.ts | yellow |
| `input-speed` | InputSpeedWidget | src/widgets/InputSpeed.ts | cyan |
| `output-speed` | OutputSpeedWidget | src/widgets/OutputSpeed.ts | cyan |
| `total-speed` | TotalSpeedWidget | src/widgets/TotalSpeed.ts | cyan |
| `context-length` | ContextLengthWidget | src/widgets/ContextLength.ts | brightBlack |
| `context-window` | ContextWindowWidget | src/widgets/ContextWindow.ts | brightBlack |
| `context-percentage` | ContextPercentageWidget | src/widgets/ContextPercentage.ts | blue |
| `context-percentage-usable` | ContextPercentageUsableWidget | src/widgets/ContextPercentageUsable.ts | green |
| `session-clock` | SessionClockWidget | src/widgets/SessionClock.ts | yellow |
| `session-cost` | SessionCostWidget | src/widgets/SessionCost.ts | green |
| `block-timer` | BlockTimerWidget | src/widgets/BlockTimer.ts | yellow |
| `terminal-width` | TerminalWidthWidget | src/widgets/TerminalWidth.ts | gray |
| `version` | VersionWidget | src/widgets/Version.ts | gray |
| `custom-text` | CustomTextWidget | src/widgets/CustomText.tsx | white |
| `custom-symbol` | CustomSymbolWidget | src/widgets/CustomSymbol.tsx | white |
| `custom-command` | CustomCommandWidget | src/widgets/CustomCommand.tsx | white |
| `link` | LinkWidget | src/widgets/Link.tsx | cyan |
| `claude-session-id` | ClaudeSessionIdWidget | src/widgets/ClaudeSessionId.ts | cyan |
| `claude-account-email` | ClaudeAccountEmailWidget | src/widgets/ClaudeAccountEmail.ts | blue |
| `sandbox-status` | SandboxStatusWidget | src/widgets/SandboxStatus.ts | green |
| `session-name` | SessionNameWidget | src/widgets/SessionName.ts | cyan |
| `free-memory` | FreeMemoryWidget | src/widgets/FreeMemory.ts | cyan |
| `session-usage` | SessionUsageWidget | src/widgets/SessionUsage.ts | brightBlue |
| `weekly-usage` | WeeklyUsageWidget | src/widgets/WeeklyUsage.ts | brightBlue |
| `extra-usage-utilization` | ExtraUsageUtilizationWidget | src/widgets/ExtraUsageUtilization.ts | green |
| `extra-usage-remaining` | ExtraUsageRemainingWidget | src/widgets/ExtraUsageRemaining.ts | green |
| `extra-usage-used` | ExtraUsageUsedWidget | src/widgets/ExtraUsageUsed.ts | green |
| `weekly-sonnet-usage` | WeeklySonnetUsageWidget | src/widgets/WeeklySonnetUsage.ts | brightBlue |
| `weekly-opus-usage` | WeeklyOpusUsageWidget | src/widgets/WeeklyOpusUsage.ts | brightBlue |
| `reset-timer` | BlockResetTimerWidget | src/widgets/BlockResetTimer.ts | brightBlue |
| `weekly-reset-timer` | WeeklyResetTimerWidget | src/widgets/WeeklyResetTimer.ts | brightBlue |
| `context-bar` | ContextBarWidget | src/widgets/ContextBar.ts | blue |
| `skills` | SkillsWidget | src/widgets/Skills.tsx | magenta |
| `thinking-effort` | ThinkingEffortWidget | src/widgets/ThinkingEffort.ts | magenta |
| `vim-mode` | VimModeWidget | src/widgets/VimMode.ts | green |
| `voice-status` | VoiceStatusWidget | src/widgets/VoiceStatus.ts | magenta |
| `remote-control-status` | RemoteControlStatusWidget | src/widgets/RemoteControlStatus.ts | blue |
| `worktree-mode` | GitWorktreeModeWidget | src/widgets/GitWorktreeMode.ts | yellow |
| `worktree-name` | GitWorktreeNameWidget | src/widgets/GitWorktreeName.ts | yellow |
| `worktree-branch` | GitWorktreeBranchWidget | src/widgets/GitWorktreeBranch.ts | yellow |
| `worktree-original-branch` | GitWorktreeOriginalBranchWidget | src/widgets/GitWorktreeOriginalBranch.ts | yellow |
| `compaction-counter` | CompactionCounterWidget | src/widgets/CompactionCounter.ts | yellow |
| `cache-timer` | CacheTimerWidget | src/widgets/CacheTimer.ts | brightCyan |

widget 实例接口中，渲染只用 `render(item, context, settings)` 和 `getDefaultColor()`；`getHooks()` 只有 `skills` 实现（返回 `[{event: "PreToolUse", matcher: "Skill"}, {event: "UserPromptSubmit"}]`），只用于 hook 同步。`getDisplayName`、`getDescription`、`getCategory`、`supportsRawValue`、`supportsColors`、`getEditorDisplay`、`handleEditorAction`、`renderEditor`、`getCustomKeybinds` 等以及 `widgets.ts` 的目录/搜索函数（`getWidgetCatalog`、`filterWidgetCatalog` 等）、`LAYOUT_WIDGET_MANIFEST` 的显示文字只服务于 TUI，忽略。`render` 时 `context.isPreview` 恒为 false，各 widget 的 preview 分支忽略。

## 7. Claude 配置目录与 hook 同步（`claude-settings.ts`、`hooks.ts`）

### 7.1 路径

```js
function getClaudeConfigDir() {
  const envConfigDir = process.env.CLAUDE_CONFIG_DIR;
  if (envConfigDir) {
    try {
      const resolvedPath = path.resolve(envConfigDir);
      if (fs.existsSync(resolvedPath)) {
        if (fs.statSync(resolvedPath).isDirectory()) return resolvedPath;
      } else {
        return resolvedPath;
      }
    } catch {}
  }
  return path.join(os.homedir(), ".claude");
}
```

即：`CLAUDE_CONFIG_DIR` 非空时取 `resolve` 后的路径，除非它已存在且不是目录（或 stat 出错），此时回退 `$HOME/.claude`。（`existsSync` 跟随符号链接。）

- `getClaudeSettingsPath() = <configDir>/settings.json`
- `getClaudeJsonPath()`：`CLAUDE_CONFIG_DIR` 非空且 configDir 等于其 resolve 结果 → `<configDir>/.claude.json`；否则 `dirname(configDir)/.claude.json`（默认即 `$HOME/.claude.json`）。

### 7.2 渲染期读取（供 widget 使用）

- `getLayeredSettingsCandidatePathsByPriority(cwd)`：`[<cwd>/.claude/settings.local.json, <cwd>/.claude/settings.json, <configDir>/settings.local.json, <configDir>/settings.json]`，按字符串去重保序。
- `getVoiceConfig(cwd)` / `getSandboxConfig(cwd)`：按上述优先级逐个读取。读文件失败：ENOENT 视为文件不存在，其他错误视为"文件存在但无值"。解析失败、键缺省或为 null、子 schema（`{enabled?: boolean}`，对象类型；非对象或 enabled 非布尔都使 safeParse 失败）失败都视为"存在但无值"。第一个得到布尔 `enabled` 的层返回 `{enabled}`；都没有时，若任一文件存在则 `{enabled: false}`，否则 null。读取的键分别是 `voice` 和 `sandbox`。
- `getRemoteControlStatus(sessionId)`：`sessionId` 为空返回 null；`readdirSync(<configDir>/sessions)`（失败返回 null，顺序为文件系统返回顺序，不排序）；只看 `.json` 结尾的文件，读或解析失败跳过；schema `{sessionId?: string, bridgeSessionId?: string|null}` 不通过或 `sessionId` 不等于目标则跳过；命中第一个时返回 `{ enabled: typeof bridgeSessionId === "string" && bridgeSessionId.length > 0 }`；全部不命中返回 null。
- 这些函数都只读，不缓存。

### 7.3 hook 同步（渲染期唯一触发点：§5.4 的 `saveSettings`）

`syncWidgetHooks(settings)`：

1. 收集需要的 hook：遍历所有行的 item，`getWidget(type)` 有 `getHooks` 的，按 `${event}:${matcher ?? ""}` 去重保序。实际只有 `skills`。
2. `loadClaudeSettings`：`<configDir>/settings.json` 不存在为 `{}`；读取或 JSON 解析失败则抛出 → 整个同步被 `saveSettings` 吞掉，不写任何文件。
3. 取 `hooks = claudeSettings.hooks ?? {}`，剥离受管条目：对每个事件数组，`_tag === "ccstatusline-managed"` 的条目删除；其余条目若有 `hooks` 数组，删除其中 `command` 匹配 `/ccstatusline.* --hook(?:\s|$)/` 的项，删光则删除该条目；事件数组变空则删除该事件键。
4. `statusCommand = claudeSettings.statusLine?.command ?? null`（重新读一次文件）。为假值（缺省或空串）时：`claudeSettings.hooks = 剩余 hooks 非空 ? hooks : undefined`，保存后结束。
5. 否则 `hookCommand = statusCommand + " --hook"`，对每个需要的 hook 在 `hooks[event]` 末尾追加 `{ _tag: "ccstatusline-managed", hooks: [{ type: "command", command: hookCommand }], matcher?: def.matcher }`（键序 `_tag, hooks, matcher`；事件键不存在时新建在对象末尾）。再按第 4 步方式赋值并保存。
6. `saveClaudeSettings`：若 settings.json 已存在，先把其原始内容复制到 `settings.json.bak`；`mkdir -p` 目录；直接（非原子）写入 `JSON.stringify(obj, null, 2)`，无结尾换行。`hooks` 为 undefined 时该键不出现。

后果：只要 updatemessage 被打印，`<configDir>/settings.json` 都会被重写（不存在时创建为 `{}`），已存在时生成 `.bak`。

## 8. `--hook` 模式与技能记录

### 8.1 写入（`hook-handler.ts`）

读入全部 stdin（stdin 是 TTY 时为 null，直接结束）。以下任何异常都被吞掉，stdout 无输出，退出码 0。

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
// 追加一行到 $HOME/.cache/ccstatusline/skills/skills-<sessionId>.jsonl（自动 mkdir -p）
JSON.stringify({ timestamp: new Date().toISOString(), session_id: sessionId, skill: skillName, source: data.hook_event_name }) + "\n"
```

- 目录基于 `os.homedir()`，与 `CLAUDE_CONFIG_DIR` 无关。
- `skill` 可能是非字符串（如数字 7），照样写入（读取时被过滤）。`sessionId` 直接拼进文件名（原版不做清洗）。
- `/review:deep now` → `review:deep`；`/a.b` 不匹配；前导空格不匹配。

### 8.2 读取 `getSkillsMetrics(sessionId)`

文件不存在或读取异常返回 `{ totalInvocations: 0, uniqueSkills: [], lastSkill: null }`。否则：内容 `trim()` 后按 `\n` 切分，丢弃 `trim()` 为空的行，逐行 `JSON.parse`（失败丢弃），只保留 `skill` 与 `session_id` 都是字符串的对象（不校验 session_id 是否等于当前会话）。结果为空同样返回 EMPTY。否则 `totalInvocations = 条数`，`uniqueSkills` 为从后往前去重的技能名（最近使用在前），`lastSkill = 最后一条的 skill`。

## 9. 外部依赖汇总（本规格范围）

| 类别 | 内容 |
| --- | --- |
| 环境变量 | `HOME`（`os.homedir()`）、`CLAUDE_CONFIG_DIR`、`CCSTATUSLINE_WIDTH` |
| 命令 | `/bin/sh -c "ps -o ppid= -p <pid>"`、`ps -o tty= -p <pid>`、`stty -F /dev/<tty> size`、`stty -f ...`、`stty size < ...`（均追加 `2>/dev/null \| awk '{print $2}'`）、`tput cols 2>/dev/null`；无超时；stderr 忽略 |
| 读文件 | ccstatusline 配置；`$HOME/.cache/ccstatusline/skills/skills-<session_id>.jsonl`；Claude 分层 settings、`<configDir>/sessions/*.json`（由 widget 触发） |
| 写文件 | ccstatusline 配置（缺省时写默认、迁移后、updatemessage 递减时；原子 rename）；`<configDir>/settings.json` 与 `.bak`（hook 同步）；技能 jsonl（`--hook`） |
| 网络 | 本规格范围内无；用量 API 仅经 §5.5 触发 |

## 10. 覆盖的 src 模块

`src/types/ColorLevel.ts`、`src/types/FlexMode.ts`、`src/types/PowerlineConfig.ts`、`src/types/Widget.ts`、`src/types/Settings.ts`、`src/types/StatusJSON.ts`、`src/utils/guid.ts`、`src/utils/migrations.ts`、`src/utils/config.ts`、`src/utils/clone-settings.ts`（仅 TUI 使用的深拷贝，渲染不涉及）、`src/utils/claude-settings.ts`（渲染相关部分；安装/卸载/命令检测/`claude --version`/refreshInterval 属于 TUI 与安装器）、`src/widgets/index.ts`、`src/utils/widget-manifest.ts`、`src/utils/widgets.ts`、`src/utils/hooks.ts`、`src/utils/hook-handler.ts`、`src/utils/skills.ts`、`src/utils/usage-prefetch.ts`、`src/utils/terminal.ts`（`getTerminalWidth`、`getPackageVersion`）、`src/utils/separator-index.ts`、`src/utils/powerline-theme-index.ts`、`src/ccstatusline.ts`；以及 `src/utils/renderer.ts` 中的 `buildConfigWarningBadge`、`preRenderAllWidgets`、`countPowerlineStartCapSlots`。

## 11. 对照用例说明

用例在 `tests/ccstatusline/cases/01-core-*.json`。`settings` 为 JSON 值时序列化后写入配置文件；为字符串时作为文件原文（`01-core-config-invalid-04` 的内容是 JSON 字符串字面量，按任一方式写入都得到相同结果）。`stdin` 为字符串时作为原始字节送入（`01-core-stdin-invalid-03/04`）。`stdin-invalid-*` 期望 stdout 为空、退出码 1。所有用例均设置 `CCSTATUSLINE_WIDTH=120`。

`--hook` 模式无法用当前用例格式表达（需要命令行参数），已手工验证 §8 行为；技能读取由 `01-core-skills-*` 通过 `setup` 预写文件覆盖。

## 12. 仍不确定的点

- 配置文件改写（迁移、updatemessage 递减）与 Claude settings 的 hook 同步是渲染路径上的真实副作用。若 Rust 版作为 `statusLine.command`，hook 命令会变成 `<Rust 命令> --hook`；是否完整复刻 hook 同步（含 `.bak`）需要实现时决定，stdout 不受影响。
- 写回配置时的 JS 数字格式（如 `1e+21`）与键序只在极端输入下与常见 JSON 库不同，对照脚本目前只比较 stdout，未逐字节验证写回文件。
- `getRemoteControlStatus` 遍历 `sessions/` 的顺序依赖文件系统；多个文件匹配同一 sessionId 时结果可能与原版不同（原版本身也不稳定）。
- zod 错误信息文字（stderr）未规定；如需一致需复刻 zod v4 的 issue 格式。
