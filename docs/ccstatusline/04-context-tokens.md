# 04 上下文与 Token 类 widget

本文描述 ccstatusline-zh 2.2.25 中上下文、Token、缓存、费用、模型、输出风格、思考力度、版本、终端宽度这些 widget 的渲染规则，目标是照着实现即可得到字节级一致的输出。

整行拼接、分隔符、颜色 ANSI 序列、`\xa0` 替换、padding、powerline、flex 等由渲染器负责，不在本文范围内；本文只规定每个 widget 的 `render()` 返回的字符串（或 `null`）。`render()` 返回 `null` 或 `""` 时，渲染器把它当作空内容处理。

对照用例：`tests/ccstatusline/cases/04-context-*.json`（81 个）。

## 1. 公共约定

### 1.1 widget item 字段

| 字段 | 用途 |
| --- | --- |
| `type` | widget 类型，见各节 |
| `rawValue` | `true` 时只输出值，不带标签前缀。`settings.minimalistMode === true` 时渲染器把每个 item 视为 `rawValue: true`（`preRenderAllWidgets`：`context.minimalist ? { ...widget, rawValue: true } : widget`） |
| `metadata` | `Record<string,string>`。布尔开关只在值严格等于字符串 `"true"` 时生效（`isMetadataFlagEnabled`：`item.metadata?.[key] === "true"`；`"TRUE"`、`"1"` 都视为关闭） |
| `color` / `backgroundColor` / `bold` | 由渲染器处理；未设置 `color` 时用下表的默认色 |

`formatRawOrLabeledValue(item, label, value)`：`item.rawValue ? value : label + value`。

各 widget 的默认前景色（`getDefaultColor()`）：

| type | 默认色 | type | 默认色 |
| --- | --- | --- | --- |
| `tokens-input` | `blue` | `context-percentage` | `blue` |
| `tokens-output` | `white` | `context-percentage-usable` | `green` |
| `tokens-cached` | `cyan` | `context-bar` | `blue` |
| `tokens-total` | `cyan` | `session-cost` | `green` |
| `cache-hit-rate` | `green` | `model` | `cyan` |
| `cache-read` | `green` | `output-style` | `cyan` |
| `cache-write` | `yellow` | `thinking-effort` | `magenta` |
| `context-length` | `brightBlack` | `version` | `gray` |
| `context-window` | `brightBlack` | `terminal-width` | `gray` |

实测（colorLevel 2）：`blue`→`\x1b[38;5;26m`，`white`→`38;5;188`，`cyan`→`38;5;30`，`green`→`38;5;70`，`yellow`→`38;5;178`，`brightBlack`→`38;5;59`，`magenta`→`38;5;96`；`gray` 不输出任何颜色序列。颜色映射以渲染器规格为准。

所有 widget 的 `getEditorDisplay`、`handleEditorAction`、`getCustomKeybinds`、`getDescription`、`getDisplayName`、`getCategory`、`supportsRawValue`、`supportsColors` 以及 `cycleContextSliderMode`、`toggleMetadataFlag`、`getCacheModifierText` 等只服务于 TUI 编辑器，渲染时忽略。`context.isPreview` 分支只在 TUI 预览中出现，命令行渲染时恒为 `false`，忽略。

### 1.2 stdin 字段（StatusJSON）

stdin 先经 zod `StatusJSONSchema.safeParse` 校验（整体校验与失败退出由通用规格描述）。与本文相关的字段及其约束：

| 字段 | 类型 |
| --- | --- |
| `transcript_path` | string，可选 |
| `model` | string，或 `{ id?: string, display_name?: string }`，可选 |
| `version` | string，可选 |
| `output_style.name` | string，可选 |
| `effort` | `{ level?: string \| null } \| null`，可选。`level` 为其他类型时校验失败 |
| `cost.total_cost_usd` | CoercedNumber，可选（不允许 `null`） |
| `context_window` | 对象或 `null`，可选 |
| `context_window.context_window_size` / `total_input_tokens` / `total_output_tokens` / `used_percentage` / `remaining_percentage` | CoercedNumber，可为 `null` |
| `context_window.current_usage` | CoercedNumber，或 `{ input_tokens?, output_tokens?, cache_creation_input_tokens?, cache_read_input_tokens? }`（各为 CoercedNumber），可为 `null` |

CoercedNumber：值为字符串时先 `trim()`，非空且 `Number(trimmed)` 有限则替换为该数字，否则保留原字符串（随后 `z.number()` 校验失败）。例如 `" 12.3456 "` → `12.3456`，`"200000"` → `200000`。

### 1.3 数字格式化（必须复刻 JS 语义）

**`Number.prototype.toFixed(f)`**：按双精度值的**精确十进制展开**舍入，恰好平局时取绝对值较大的一方（相当于对精确值 round-half-up）；`x < 0` 时输出 `"-"` + `(-x).toFixed(f)`，因此 `(-0.001).toFixed(2)` = `"-0.00"`，而 `-0` 不小于 0，`(-0).toFixed(1)` = `"0.0"`；`NaN` → `"NaN"`；`|x| >= 1e21` 时返回 `String(x)`。

Rust 的 `format!("{:.N}")` 对精确平局用 round-half-to-even，并且对 `-0.0` 输出 `-0.0`，与 JS 不同：

| x | JS toFixed | Rust `{:.N}` |
| --- | --- | --- |
| `0.25`, f=1 | `0.3` | `0.2` |
| `18.5`, f=0 | `19` | `18` |
| `0.125`, f=2 | `0.13` | `0.12` |
| `42.25`, f=1 | `42.3` | `42.2` |
| `1.005`, f=2 | `1.00` | `1.00`（1.005 的精确值小于平局点） |
| `-0.0`, f=1 | `0.0` | `-0.0` |

实现建议：用 `format!("{:.1100}", x.abs())` 取得精确十进制展开（Rust 带精度格式化是精确的），再在第 f 位手工做 round-half-up，最后按上面的符号规则加 `-`。

**`Number.prototype.toString()`**（`formatTokens` 在 `count < 1000` 时使用）：JS 最短往返表示，整数值不带小数点（`5`），非整数如 `140.00000000000003`，绝对值 `>= 1e21` 或 `< 1e-6` 时使用指数形式（`1e-7`）。Rust `{}` 不会输出指数形式，需用与 JS 一致的格式化（如 `ryu-js` crate）。

**`Math.round(x)`**：最接近的整数，平局向 +∞。本文中所有调用的参数都非负（或 NaN），此时与 Rust `f64::round` 结果相同；`NaN` 保持 `NaN`。

**`Math.min(100, NaN)`** 返回 `NaN`；Rust `f64::min(100.0, NaN)` 返回 `100.0`。凡是 JS `Math.min/Math.max` 处都要保留 NaN 传播（见 5.4 的 `NaN%`）。

### 1.4 `formatTokens(count, decimals = 1)`

```js
function formatTokens(count, decimals = 1) {
  if (count >= 1e6 - 500 / 10 ** decimals)
    return `${(count / 1e6).toFixed(1)}M`;
  if (count >= 1000)
    return `${(count / 1000).toFixed(decimals)}k`;
  return count.toString();
}
```

- M 阈值：`decimals=1` 时为 `999950`，`decimals=0` 时为 `999500`。M 分支**总是** `toFixed(1)`，与 `decimals` 无关。
- 例：`999` → `999`；`1000` → `1.0k`；`1250` → `1.3k`；`999949` → `999.9k`；`999950` → `1.0M`；`12345678` → `12.3M`；`decimals=0`：`18500` → `19k`，`200000` → `200k`，`999500` → `1.0M`。
- `count < 1000` 时直接 `toString()`，可能出现 `140.00000000000003`、负数 `-5`。

## 2. 数据来源

### 2.1 `getContextWindowMetrics(data)`（src/utils/context-window.ts）

```js
function toFiniteNonNegativeNumber(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return Math.max(0, value);
}
```

`data.context_window` 为 `undefined`/`null` 时所有字段都是 `null`。否则：

1. `windowSize` = `toFiniteNonNegativeNumber(context_window_size)`，且必须 `> 0`，否则 `null`。
2. `totalInputTokens` / `totalOutputTokens` = `toFiniteNonNegativeNumber(total_input_tokens / total_output_tokens)`（负数钳为 0，`null` 保持 `null`）。
3. `current_usage`：
   - 是 number：`currentUsageTotalTokens` = `contextLengthTokens` = `toFiniteNonNegativeNumber(current_usage)`，`cachedTokens = null`。
   - 是对象：各字段 `toFiniteNonNegativeNumber(...) ?? 0`，记 `input, output, creation, read`；`currentUsageTotalTokens = input+output+creation+read`，`contextLengthTokens = input+creation+read`（不含 output），`cachedTokens = creation+read`。
   - 其他（缺失或 `null`）：三者都为 `null`。
4. `rawUsedPercentage` / `rawRemainingPercentage` = `toFiniteNonNegativeNumber(used_percentage / remaining_percentage)`。
5. `usedTokensFromPercentage` = `rawUsedPercentage/100*windowSize`（两者都非 null 时，按此运算顺序：先除 100 再乘），否则 `null`。
6. `usedTokens = currentUsageTotalTokens ?? usedTokensFromPercentage`。
7. `usedPercentage`：`rawUsedPercentage` 非 null 时为 `clamp(rawUsedPercentage, 0, 100)`；否则 `usedTokens` 与 `windowSize` 都非 null 时为 `clamp(usedTokens/windowSize*100, 0, 100)`；否则 `null`。
8. `remainingPercentage`：widget 不使用。
9. 返回的 `contextLengthTokens` 为 `contextLengthTokens ?? usedTokens`。
10. `totalTokens`：widget 不使用。

`getContextWindowTurnCacheTokens(data)`：仅当 `context_window.current_usage` 是对象（非 null）时返回 `{ read, creation, input }`（各字段同上取 `?? 0`），否则 `null`。

### 2.2 `tokenMetrics`（src/utils/jsonl-metrics.ts `getTokenMetrics`）

主流程：`data.transcript_path` 为真值（非空字符串）时**总是**计算 `tokenMetrics`，因此只要 stdin 带 `transcript_path`，`tokenMetrics` 就非 `null`：

- 文件不存在（`fs.existsSync` 为假）：返回全 0。
- 读取或处理过程中抛异常（例如路径是目录）：返回全 0。

全 0 对象：`{ inputTokens: 0, outputTokens: 0, cachedTokens: 0, cacheReadTokens: 0, cacheCreationTokens: 0, totalTokens: 0, contextLength: 0 }`。

读取：整个文件按 UTF-8 读入，`content.trim().split("\n").filter(line => line.length > 0)`；每行 `JSON.parse`，失败视为 `null` 跳过（JSON 只把空格、`\t`、`\n`、`\r` 当空白，所以行尾 `\r` 不影响解析；整个文件首尾由 JS `trim()` 去除，包括开头的 BOM `U+FEFF`）。

```js
for (const line of lines) {
  const data = parseJsonlLine(line);
  if (data?.message?.usage) {
    parsedEntries.push(data);
    if (Object.hasOwn(data.message, "stop_reason")) hasStopReasonField = true;
  }
}
const entriesToCount = hasStopReasonField ? parsedEntries.filter((data, index) => {
  const stopReason = data.message?.stop_reason;
  return Boolean(stopReason) || stopReason === null && index === parsedEntries.length - 1;
}) : parsedEntries;
for (const data of entriesToCount) {
  const usage = data.message?.usage;
  if (!usage) continue;
  inputTokens += usage.input_tokens || 0;
  outputTokens += usage.output_tokens || 0;
  cacheReadTokens += usage.cache_read_input_tokens ?? 0;
  cacheCreationTokens += usage.cache_creation_input_tokens ?? 0;
  if (data.isSidechain !== true && data.timestamp && !data.isApiErrorMessage) {
    const entryTime = new Date(data.timestamp);
    if (!mostRecentTimestamp || entryTime > mostRecentTimestamp) {
      mostRecentTimestamp = entryTime;
      mostRecentMainChainEntry = data;
    }
  }
}
if (mostRecentMainChainEntry?.message?.usage) {
  const usage = mostRecentMainChainEntry.message.usage;
  contextLength = (usage.input_tokens || 0) + (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0);
}
cachedTokens = cacheReadTokens + cacheCreationTokens;
totalTokens = inputTokens + outputTokens + cachedTokens;
```

要点：

- 只有 `message.usage` 为真值的条目参与（`parsedEntries`）。
- 只要任一条目的 `message` **拥有** `stop_reason` 键（值可为 `null`），就启用过滤：保留 `stop_reason` 为真值的条目；`stop_reason === null` 的条目只有在它是 `parsedEntries` 的最后一个时保留；没有 `stop_reason` 键的条目被排除。没有任何条目带该键时全部计入（旧格式）。
- 总量包含 sidechain 和 `isApiErrorMessage` 条目；`contextLength` 只取“主链”条目中时间最新的一条：`isSidechain !== true`、`timestamp` 为真值、`isApiErrorMessage` 为假值。时间比较严格大于，相同时间保留先出现的；`new Date(...)` 无效时比较结果恒为假（若第一条主链条目时间无效，它会一直保持为“最新”，因为 Invalid Date 对象是真值）。
- `input_tokens`、`output_tokens` 用 `|| 0`，缓存字段用 `?? 0`。Claude Code 写入的都是数字；非数字值（例如字符串）在 JS 中会走弱类型拼接，Rust 不需要复刻（见文末不确定点）。
- 时间解析：Claude Code 写入 ISO 8601（`2026-01-01T00:00:00.000Z`），按 JS `Date` 的 ISO 规则解析为毫秒数即可；数字类型的 `timestamp` 按毫秒值处理。

### 2.3 模型上下文窗口（src/utils/model-context.ts）

常量：`DEFAULT_CONTEXT_WINDOW_SIZE = 200000`，`USABLE_CONTEXT_RATIO = 0.8`，环境变量 `CCSTATUSLINE_CONTEXT_SIZE_FALLBACK`。

**`getModelContextIdentifier(model)`**：

- string：`trim()` 后非空则返回，否则 `undefined`。
- 对象：`id = model.id?.trim()`，`displayName = model.display_name?.trim()`；两者都为非空时返回 `` `${id} ${displayName}` ``，否则返回 `id ?? displayName`（注意 `??`：`id` 为 `""` 时返回 `""`，效果等同无标识）。
- JS `trim()` 去除的字符集见 6.3。

**`getFallbackContextWindowSize()`**：环境变量非空时 `Number.parseInt(raw, 10)`，结果有限且 `> 0` 则使用，否则 `200000`。`parseInt` 语义：跳过前导 JS 空白，可选 `+`/`-`，读取最长十进制数字前缀，没有数字则 NaN。例：`"300000abc"` → 300000，`"1e6"` → 1，`"0"` → 回到 200000。

**`parseContextWindowSize(modelIdentifier)`**：

```js
const delimitedMatch = /(?:\(|\[)\s*(\d+(?:[,_]\d+)*(?:\.\d+)?)\s*([km])\s*(?:\)|\])/i.exec(modelIdentifier);
if (delimitedMatch) {
  const parsed2 = Number.parseFloat(delimitedMatch[1].replace(/[,_]/g, ""));
  if (Number.isFinite(parsed2) && parsed2 > 0)
    return Math.round(parsed2 * (delimitedMatch[2].toLowerCase() === "m" ? 1e6 : 1000));
}
const contextMatch = /\b(\d+(?:[,_]\d+)*(?:\.\d+)?)\s*([km])(?:\s*(?:token\s*)?context)?\b/i.exec(modelIdentifier);
if (!contextMatch) return null;
const parsed = Number.parseFloat(contextMatch[1].replace(/[,_]/g, ""));
if (!Number.isFinite(parsed) || parsed <= 0) return null;
return Math.round(parsed * (contextMatch[2].toLowerCase() === "m" ? 1e6 : 1000));
```

- 先找括号/方括号包裹的 `(1m)`、`[1.5m]`、`(1_000k)`；左右括号类型可以不配对（`(1m]` 也匹配）。值不为正时继续尝试第二个正则（从字符串开头重新搜索）。
- 第二个正则匹配裸的 `500K`、`1M context`、`500k token context`；`\b` 要求数字前和单位（或 `context`）后是单词边界，例如 `claude-opus-4-6` 不会匹配，`foo-128k` 匹配 128000。
- Rust 实现要点：JS 正则不带 `u` 标志，`\d`、`\s`、`\b` 与大小写折叠都按 ASCII/JS 规则；Rust `regex` 默认 Unicode，需要写成 `(?i-u)` 或显式字符类（`[0-9]`），`\s` 用 JS 空白集合（ASCII 输入下等价于 `[\t\n\v\f\r ]`，另含 `\u00a0` 等 Unicode 空白，见 6.3），避免 Kelvin 符号 `U+212A` 被当作 `k`。
- 匹配采用最左优先、回溯优先级，Rust `regex` 的 leftmost-first 语义对这两个模式给出相同的匹配。

**`getContextConfig(modelIdentifier, contextWindowSize)`**：

1. `contextWindowSize` 是有限正数：`maxTokens = contextWindowSize`。
2. 否则若 `modelIdentifier` 非空且 `parseContextWindowSize` 非 null：`maxTokens` = 解析值。
3. 否则 `maxTokens = getFallbackContextWindowSize()`。

`usableTokens = Math.floor(maxTokens * 0.8)`。优先级：stdin 窗口 > 模型名 > 环境变量 > 200000。

### 2.4 `calculateContextPercentageMetrics(context)`（src/utils/context-percentage.ts）

```js
const contextWindowMetrics = getContextWindowMetrics(context.data);
const contextConfig = getContextConfig(getModelContextIdentifier(context.data?.model), contextWindowMetrics.windowSize);
if (contextWindowMetrics.usedPercentage !== null) return { usedPercentage: contextWindowMetrics.usedPercentage, ... };
if (!context.tokenMetrics) return null;
return { usedPercentage: Math.min(100, context.tokenMetrics.contextLength / contextConfig.maxTokens * 100), ... };
```

## 3. Token widget

| type | 标签 | 来源优先级 |
| --- | --- | --- |
| `tokens-input` | `输入: ` | `tokenMetrics.inputTokens` → `context_window.total_input_tokens` → `null` |
| `tokens-output` | `输出: ` | `tokenMetrics.outputTokens` → `context_window.total_output_tokens` → `null` |
| `tokens-cached` | `缓存: ` | `tokenMetrics.cachedTokens` → `null` |
| `tokens-total` | `合计: ` | `tokenMetrics.totalTokens` → `null` |

输出 `formatRawOrLabeledValue(item, 标签, formatTokens(值))`。

- 只要 stdin 有 `transcript_path`，即使文件不存在，也用 `tokenMetrics`（显示 `0`），不会回退到 `context_window.total_*`。
- `total_*` 经 `toFiniteNonNegativeNumber`：负数显示 `0`，`null` 隐藏。

## 4. 缓存 widget

`cache-hit-rate`（标签 `缓存命中: `）、`cache-read`（`缓存读取: `）、`cache-write`（`缓存写入: `）。

metadata：

| 键 | 含义 |
| --- | --- |
| `cacheScopeSession` | `"true"` 时用会话累计（`tokenMetrics`），否则用本轮（`context_window.current_usage`） |
| `hideWhenEmpty` | `"true"` 时空数据隐藏 |

取数（`getCacheTokens`）：

- 会话：`tokenMetrics` 为 null 时返回 null；否则 `{ read: cacheReadTokens ?? 0, creation: cacheCreationTokens ?? 0, input: inputTokens }`。
- 本轮：`getContextWindowTurnCacheTokens(data)`（`current_usage` 为数字时返回 null）。

计算：

- 命中率 = `read / (read + creation) * 100`，分母为 0 时 `null`。
- 读取占比 = `read / (input + read + creation) * 100`，写入占比 = `creation / (input + read + creation) * 100`，分母为 0 时 `null`。
- `formatTokensWithPercentage(n, p)`：`p === null` 时为 `formatTokens(n)`，否则 `` `${formatTokens(n)} (${p.toFixed(1)}%)` ``。

渲染：

```js
// cache-hit-rate
if (!tokens) return hideWhenEmpty ? null : label("n/a");
if (hitRate === null) return hideWhenEmpty ? null : label("0.0%");
if (hitRate === 0 && hideWhenEmpty) return null;
return label(`${hitRate.toFixed(1)}%`);
// cache-read（cache-write 把 read 换成 creation、占比换成写入占比）
if (!tokens) return hideWhenEmpty ? null : label("n/a");
if (tokens.read === 0 && hideWhenEmpty) return null;
return label(formatTokensWithPercentage(tokens.read, getCacheReadPercentage(tokens)));
```

例：`current_usage = {input:1000, output:500, read:48000, creation:2000}` → `缓存命中: 96.0%`、`缓存读取: 48.0k (94.1%)`、`缓存写入: 2.0k (3.9%)`；全 0 → `缓存命中: 0.0%`、`缓存读取: 0`、`缓存写入: 0`。

## 5. 上下文 widget

### 5.1 `context-length`

标签 `上下文: `（直接字符串拼接，等价于 `formatRawOrLabeledValue`）。

1. `getContextWindowMetrics(data).contextLengthTokens` 非 null → `formatTokens(它)`。即：`current_usage` 对象时为 input+creation+read（不含 output）；`current_usage` 为数字时为该数字；都没有时为 `used_percentage/100*context_window_size`。
2. 否则 `tokenMetrics` 非 null → `formatTokens(tokenMetrics.contextLength)`。
3. 否则 `null`。

### 5.2 `context-window`

标签 `窗口: `。`total = getContextWindowMetrics(data).windowSize`；为 null 时 `total = getContextConfig(getModelContextIdentifier(data.model)).maxTokens`（不需要 transcript，总能得到值）。`total <= 0` 时 `null`（实际不会发生）。输出 `formatTokens(total)`，例如 `窗口: 200.0k`、`窗口: 1.0M`。

### 5.3 `context-percentage`

metadata：`inverse`（`"true"` 显示剩余），`display`（`"slider"` / `"slider-only"`，其他值视为 `"none"`）。

```js
const label = isInverse ? "剩余: " : "已用: ";
const m = calculateContextPercentageMetrics(context);
if (m === null) return null;
const p = isInverse ? 100 - m.usedPercentage : m.usedPercentage;
return formatRawOrLabeledValue(item, label, renderContextSlider(sliderMode, p) ?? `${p.toFixed(1)}%`);
```

- 剩余固定为 `100 - used`，不读 `remaining_percentage`。
- 有 `used_percentage` 时直接用（钳到 [0,100]），不需要窗口大小；否则用 `current_usage` 总量（**含 output**）/ 窗口；再否则用 transcript 的 `contextLength / maxTokens`。

`renderContextSlider(mode, percent)`：

- `"none"` → `null`（走 `toFixed(1)%` 文本）。
- `"slider"` → `` `${makeSliderBar(percent)} ${percent.toFixed(1)}%` ``。
- `"slider-only"` → `makeSliderBar(percent)`。

### 5.4 `context-percentage-usable`

metadata 与 5.3 相同，标签相同（`已用: ` / `剩余: `）。

```js
const contextWindowMetrics = getContextWindowMetrics(context.data);
const contextConfig = getContextConfig(getModelContextIdentifier(context.data?.model), contextWindowMetrics.windowSize);
if (contextWindowMetrics.contextLengthTokens !== null) {
  const used = Math.min(100, contextWindowMetrics.contextLengthTokens / contextConfig.usableTokens * 100);
  ...
}
if (context.tokenMetrics) {
  const used = Math.min(100, context.tokenMetrics.contextLength / contextConfig.usableTokens * 100);
  ...
}
return null;
```

- 分子是 `contextLengthTokens`（不含 output），分母是 `floor(maxTokens*0.8)`。
- `usableTokens` 为 0（窗口为 1）时：`0/0` 得 `NaN`，`Math.min(100, NaN)` 仍是 `NaN`，输出 `已用: NaN%`；slider 为 10 个 `░` 加 ` NaN%`。正数除以 0 得 `Infinity`，钳为 100。

### 5.5 `context-bar`

metadata `display`：`"progress"`（32 格）、`"slider"`、`"slider-only"`，其他值或缺失为 `"progress-short"`（16 格）。标签 `上下文: `。

```js
const m = getContextWindowMetrics(context.data);
let total = m.windowSize;
let used = m.contextLengthTokens;
if (used === null && context.tokenMetrics) used = context.tokenMetrics.contextLength;
if (total === null && context.tokenMetrics) total = getContextConfig(getModelContextIdentifier(context.data?.model)).maxTokens;
if (used === null || total === null || total <= 0) return null;
const clampedPercent = Math.max(0, Math.min(100, used / total * 100));
const usedDisplay = formatTokens(used, 0);
const totalDisplay = formatTokens(total, 0);
// slider:      `${makeSliderBar(clampedPercent)} ${usedDisplay}/${totalDisplay} (${Math.round(clampedPercent)}%)`
// slider-only: makeSliderBar(clampedPercent)
// progress / progress-short:
//              `${makeUsageProgressBar(clampedPercent, 32 或 16)} ${usedDisplay}/${totalDisplay} (${Math.round(clampedPercent)}%)`
```

- 没有 stdin 窗口大小时，只有存在 `tokenMetrics`（即有 `transcript_path`）才用模型/环境变量推断窗口，否则隐藏。
- `formatTokens(…, 0)`：`50000` → `50k`，`18500` → `19k`，`1000000` → `1.0M`。
- 例：`[████░░░░░░░░░░░░] 50k/200k (25%)`、`▓▓▓░░░░░░░ 50k/200k (25%)`。

### 5.6 进度条字符

`makeSliderBar(percent, width = 10, options)`（src/widgets/shared/usage-display.ts，`SLIDER_WIDTH = 10`）：

```js
const clamped = Math.max(0, Math.min(100, percent));
const filled = Math.round(clamped / 100 * width);
const cursorPos = options?.cursorPercent !== undefined
  ? Math.min(Math.floor(Math.max(0, Math.min(100, options.cursorPercent)) / 100 * width), width - 1) : -1;
for (i = 0; i < width; i++) bar += i === cursorPos ? "│" : i < filled ? "▓" : "░";
```

`makeUsageProgressBar(percent, width = 15)`（src/utils/usage-windows.ts，ContextBar 使用）：

```js
const filled = Math.round(percent / 100 * width);
return "[" + "█".repeat(filled) + "░".repeat(width - filled) + "]";
```

`makeTimerProgressBar2(percent, width, options)`（src/widgets/shared/progress-bar.ts，供用量类 widget 使用）：与 `makeSliderBar` 相同的算法，但填充字符为 `█`，`width` 无默认值。

字符：`█` U+2588，`▓` U+2593，`░` U+2591，`│` U+2502。本文的 widget 都不传 `cursorPercent`。NaN 百分比时 `filled` 为 NaN，`i < NaN` 恒假，全部为 `░`。

## 6. 其他 widget

### 6.1 `session-cost`

`cost.total_cost_usd` 为 `undefined` 时 `null`；否则 `` `$${totalCost.toFixed(2)}` ``，标签 `费用: `。例：`0.125` → `$0.13`，`1.005` → `$1.00`，`-0.001` → `$-0.00`。

### 6.2 `model`

```js
const model = context.data?.model;
const modelDisplayName = typeof model === "string" ? model : model?.display_name ?? model?.id;
if (modelDisplayName) {
  const shortName = modelDisplayName.replace(/\s*\(.*\)$/, "");
  return item.rawValue ? shortName : `模型: ${shortName}`;
}
return null;
```

- `display_name` 为 `""` 时不回退到 `id`，整体隐藏。
- 正则只替换第一个匹配：从最左边能让 `\(.*\)$` 成立的位置开始删除，例如 `claude-x (a) b (c)` → `claude-x`，`Sonnet (beta) 4` 不变。`.` 不匹配 `\n`、`\r`、`\u2028`、`\u2029`；`\s` 为 JS 空白集合。不 trim。

### 6.3 `output-style` / `version`

- `output-style`：`data.output_style.name` 为真值时输出，标签 `风格: `。
- `version`：`data.version` 为真值时输出 `` `v${version}` ``，`rawValue` 时只输出 `version`。

JS `trim()`/`\s` 空白集合（用于 2.3、6.2、7）：`\t \n \v \f \r`、空格、`\u00a0`、`\u1680`、`\u2000`–`\u200a`、`\u2028`、`\u2029`、`\u202f`、`\u205f`、`\u3000`、`\ufeff`。与 Rust `char::is_whitespace` 的差异：JS 含 `\ufeff` 而不含 `\u0085`。

### 6.4 `terminal-width`

`width = context.terminalWidth ?? getTerminalWidth()`（`context.terminalWidth` 是启动时 `getTerminalWidth()` 的结果，为 null 时原版会再探测一次，结果相同，Rust 不必重复探测）。`width` 为真值时输出 `` `${width}` ``，标签 `终端: `；否则 `null`。

`probeTerminalWidth()`（src/utils/terminal.ts）：

1. `CCSTATUSLINE_WIDTH` 非空且 `parseInt(raw, 10)` 为正整数时直接返回（`"88cols"` → 88；`"0"`、`"abc"` 继续探测）。
2. Windows 返回 null。
3. 从本进程 `pid` 开始最多向上 8 层：
   - `ps -o ppid= -p ${pid}`（`/bin/sh` 执行，stderr 忽略）→ `parseInt`，不是正整数则结束循环；`pid = ppid`。
   - `ps -o tty= -p ${pid}`，去掉所有空白；为空、`?`、`??` 时跳到下一层。
   - 依次尝试 `stty -F /dev/${tty} size 2>/dev/null | awk '{print $2}'`、`stty -f …`、`stty size < /dev/${tty} …`，结果 `trim()` 后 `parseInt` 为正整数则返回。都失败时继续下一层。
4. `tput cols 2>/dev/null` 的输出 `parseInt` 为正整数则返回，否则 null。`tput` 在没有 `TERM` 时失败；有 `TERM` 时优先用环境变量 `COLUMNS`，否则查 terminfo（stdout 是管道，拿不到 ioctl 尺寸，例如 `xterm-256color` 得到 80）。

Rust 实现建议：第 3 步用 `/proc/<pid>/stat` 读 ppid 和 `tty_nr`，把设备号映射为 `/dev/pts/N`（主设备号 136–143）或 `/dev/ttyN` 等，打开设备后用 `ioctl(TIOCGWINSZ)` 取列数（`stty size` 做的就是这件事，打开失败或列数为 0 时继续上一层），避免最多约 30 个子进程；第 4 步保留调用 `tput cols`（极少走到）。在 Claude Code 中本进程的父进程链与原版相同（都是 statusLine 命令直接启动的进程）。

### 6.5 `thinking-effort`

标签 `思考: `；值为 `formatEffort(resolveThinkingEffort(context))`：

```js
function formatEffort(resolved) {
  if (!resolved) return "default";
  return resolved.known ? resolved.value : `${resolved.value}?`;
}
```

**`normalizeThinkingEffort(value)`**：`value` 为假值返回 `undefined`；`normalized = value.toLowerCase()`；在 `["low","medium","high","xhigh","max"]` 中则 `{ value, known: true }`；匹配 `/^(?=.*[a-z0-9])[a-z0-9-]{2,20}$/`（2–20 个 `[a-z0-9-]` 且至少一个字母或数字）则 `{ value, known: false }`；否则 `undefined`。

**解析顺序**（`resolveThinkingEffort`）：

1. stdin：`effort` 为 `undefined`/`null` 或没有 `level` 键 → 下一步。`level` 不是字符串（只可能是 `null`）→ 结果 `null`，**直接**显示 `default`，不再看 transcript 和设置。`level` 是字符串 → `normalizeThinkingEffort(level)`；结果不是 `undefined` 就用它；是 `undefined`（如 `""`、`"x"`、含空格）→ 下一步。
2. transcript：`getTranscriptThinkingEffort(data.transcript_path)`，结果为 `undefined` → 下一步（`??`）。
3. Claude 设置：`normalizeThinkingEffort(settings.effortLevel)`；读取/解析失败或 `effortLevel` 不是字符串（`toLowerCase` 抛错）都被吞掉，得到 `undefined`。
4. 都没有 → `null` → `default`。

**`getTranscriptThinkingEffort(path)`**：`path` 为假值返回 `undefined`。同步读取整个文件（读取失败返回 `undefined`），按 2.2 的方式切行，**从最后一行向前**：

```js
const entry = parseJsonlLine(line);
if (typeof entry?.message?.content !== "string") continue;
const visibleContent = getVisibleText(entry.message.content).trim();
if (visibleContent.startsWith("<local-command-stdout>Set effort level to ")) {
  const effortMatch = /^<local-command-stdout>Set effort level to ([a-zA-Z0-9-]+)\b/i.exec(visibleContent);
  if (effortMatch) return normalizeThinkingEffort(effortMatch[1]);
}
if (!visibleContent.startsWith("<local-command-stdout>Set model to ")) continue;
const match = /^<local-command-stdout>Set model to[\s\S]*? with ([a-zA-Z0-9-]+) effort<\/local-command-stdout>$/i.exec(visibleContent);
return normalizeThinkingEffort(match?.[1]);
```

- 前缀判断区分大小写；正则带 `i`。
- `Set effort level to` 行正则不匹配（例如后面跟 `?`）时继续向前找；匹配则立即返回（即使归一化得到 `undefined`）。
- 遇到第一条（从后往前）`Set model to` 行就返回：没有 `with X effort` 时返回 `undefined`，**不再**看更早的行，转去读设置。
- `\b` 是 ASCII 单词边界（`[A-Za-z0-9_]`），例：`Set effort level to MAX (this session)` → `max`，`high-` 会回溯成 `high`。Rust 用 `(?-u:\b)`。`$` 只匹配字符串末尾。
- `getVisibleText` 去掉 ANSI 转义（CSI `ESC [ … 终止字节 0x40–0x7E`、OSC `ESC ] … BEL 或 ST`、其他 `ESC x` 两字节序列，以及 C1 的 CSI/OSC），定义见渲染器/ANSI 规格。`trim()` 用 6.3 的 JS 空白集合。
- `content` 为数组（结构化消息）的行跳过。

**Claude 设置文件**：`loadClaudeSettingsSync` 读取 `${getClaudeConfigDir()}/settings.json`，不存在时返回 `{}`。`getClaudeConfigDir()`：环境变量 `CLAUDE_CONFIG_DIR` 非空时取 `path.resolve(它)`（相对路径基于进程 cwd）；该路径存在且是目录，或根本不存在，都用它；存在但不是目录（或 stat 出错）时回到 `$HOME/.claude`。只读取 `effortLevel` 字段，不读取、不输出其他内容。

## 7. 外部依赖

| 依赖 | 何时 | 说明 |
| --- | --- | --- |
| `transcript_path` 文件 | stdin 带非空 `transcript_path` 时（原版每次都读） | `getTokenMetrics` 异步整文件读取；`thinking-effort` 需要回退时再同步整文件读取一次 |
| `${CLAUDE_CONFIG_DIR 或 ~/.claude}/settings.json` | `thinking-effort` 回退到设置时 | 只读 `effortLevel` |
| 环境变量 `CCSTATUSLINE_CONTEXT_SIZE_FALLBACK` | 推断窗口大小时 | `parseInt` |
| 环境变量 `CCSTATUSLINE_WIDTH` | 每次渲染（`context.terminalWidth`） | `parseInt`，正整数时跳过探测 |
| 环境变量 `CLAUDE_CONFIG_DIR`、`HOME` | 定位 Claude 设置 | |
| `ps`、`stty`、`awk`（经 `/bin/sh`）、`tput` | 未设置 `CCSTATUSLINE_WIDTH` 时每次渲染 | 见 6.4，无超时参数（`execSync` 默认无超时） |

本文涉及的 widget 没有网络请求、缓存文件、锁或后台进程。`getCachedBlockMetrics`（jsonl-cache.ts）属于 block-timer，不在本文范围。

## 8. Rust 实现与内存

- transcript 流式解析：逐行读取（`BufReader`），只反序列化 `message.usage`、`message.stop_reason`（区分“键不存在”与 `null`）、`message.content`（仅当是字符串时）、`isSidechain`、`isApiErrorMessage`、`timestamp`，其余字段用 `IgnoredAny` 跳过。重复键按 JSON.parse 语义以后出现的为准；不要用会因重复字段报错的 serde 结构体直接反序列化顶层。数字解析启用 `serde_json` 的 `float_roundtrip`，保证与 JS 一致的双精度值。
- 一次扫描同时得到两套结果，O(1) 内存，不需要保存 `parsedEntries`：
  - 累加器 A（全部 usage 条目）与 B（过滤后），以及 `hasStopReasonField`。
  - B 的“`stop_reason === null` 且为最后一个”规则：把最近一个 usage 条目暂存为 pending；遇到下一个 usage 条目时，pending 只有 `stop_reason` 为真值才计入 B（真值条目也可直接计入）；文件结束时 pending 若为 `null` 则计入 B。
  - 主链最新条目对 A、B 分别跟踪；结束时按 `hasStopReasonField` 选择。
  - 思考力度：正向扫描时记录“最后一个决定性行”的结果（`Set effort level to` 且正则匹配，或任意 `Set model to` 行），等价于原版的倒序查找，无需第二次读文件。
- 可按需计算：只有配置里存在需要 `tokenMetrics`/思考力度的 widget 时才读 transcript（原版无条件读取，但输出不受影响；其他模块的 widget 如有需要另行判断）。
- 终端宽度用 `/proc` + `ioctl` 代替 `ps`/`stty` 子进程（6.4）。

## 9. 对照用例

| 分组 | 覆盖 |
| --- | --- |
| `tokens-01`–`10` | stdin 总量、transcript 优先、stop_reason 过滤、sidechain/错误条目、坏行、文件不存在、旧格式、formatTokens 边界与舍入、负数、默认颜色、minimalistMode |
| `cache-01`–`09` | 本轮/会话范围、`n/a`、全 0、hideWhenEmpty、百分比、`"TRUE"` 不生效、默认颜色 |
| `length-01`–`07` | current_usage 对象/数字、百分比推导、transcript 回退、非整数 toString、缺字段、字符串数字 |
| `window-01`–`07` | `[1m]`、`(1M context)`、`500K token context`、`1_000k`/`[1.5m]`、环境变量回退、优先级 |
| `percentage-01`–`10` | inverse、超过 100、slider/slider-only、transcript 回退、toFixed 平局、slider 进位、默认颜色 |
| `usable-01`–`05` | usable 比例、NaN、钳到 100、百分比推导、模型推断窗口 |
| `bar-01`–`06` | 四种模式、rawValue、`formatTokens(…,0)`、超过窗口、模型推断、隐藏条件、Math.round |
| `cost-01`–`05` | toFixed(2) 舍入、字符串数字、缺失、负数 |
| `model-01`–`05` | 括号删除、仅 id、字符串模型、空 display_name、默认颜色 |
| `misc-01`–`05` | output-style、version、terminal-width（`CCSTATUSLINE_WIDTH` 覆盖；`misc-04`、`misc-05` 依赖进程树，标记 volatile） |
| `effort-01`–`12` | stdin、null、未知值、transcript 两种格式、ANSI、Set model 无 effort 的截断、设置文件、`CLAUDE_CONFIG_DIR`、损坏设置 |

所有非 volatile 用例的 `env` 都设置了 `CCSTATUSLINE_WIDTH=200`，避免宽度探测受运行环境影响。

## 10. 覆盖的 src 模块

- src/utils/context-window.ts
- src/utils/model-context.ts
- src/utils/context-percentage.ts
- src/utils/format-tokens.ts
- src/utils/jsonl-metrics.ts（`getTokenMetrics`）
- src/utils/jsonl-metadata.ts（`normalizeThinkingEffort`、`getTranscriptThinkingEffort`）
- src/utils/jsonl-lines.ts
- src/utils/terminal.ts（`probeTerminalWidth` 及辅助函数）
- src/utils/claude-settings.ts（`getClaudeConfigDir`、`getClaudeSettingsPath`、`loadClaudeSettingsSync`）
- src/widgets/shared/cache-metrics.ts、cache-scope.ts、context-inverse.ts、context-slider.ts、progress-bar.ts、raw-or-labeled.ts、metadata.ts
- src/widgets/shared/usage-display.ts（`makeSliderBar`、`SLIDER_WIDTH`）、src/utils/usage-windows.ts（仅 `makeUsageProgressBar`）
- src/widgets/TokensInput.ts、TokensOutput.ts、TokensCached.ts、TokensTotal.ts、CacheHitRate.ts、CacheRead.ts、CacheWrite.ts、ContextLength.ts、ContextWindow.ts、ContextPercentage.ts、ContextPercentageUsable.ts、ContextBar.ts、SessionCost.ts、Model.ts、OutputStyle.ts、ThinkingEffort.ts、Version.ts、TerminalWidth.ts

## 11. 仍不确定的点

- transcript 中 `usage` 字段为非数字（字符串、布尔）时，JS `+=` 会产生字符串拼接等弱类型结果，本规格未复刻；Claude Code 实际只写数字。
- `timestamp` 为非 ISO 字符串时 V8 的宽松日期解析规则未逐一复刻；只保证 ISO 8601 与数字毫秒。
- 终端宽度探测中 `ps -o tty=` 对非常见设备（主设备号不是 pts/tty 的设备）的命名，与 `/proc` 方案的映射可能不同；未在真实多种终端上对比。
- `CCSTATUSLINE_WIDTH` 未设置时的宽度依赖进程树和 `TERM`/`COLUMNS`，对照用例只能标记 volatile。
- `gray` 默认色在 colorLevel 2 下不输出颜色序列（实测），原因属于渲染器颜色映射，需由渲染器规格确认。
- `|x| >= 1e21` 时 `toFixed` 退化为指数形式字符串，只在极端费用或 token 值时出现，未做用例。
