# 05 Transcript 统计与速度

对象：ccstatusline-zh 2.2.25（`dist/ccstatusline.js`）中所有读取 Claude Code transcript JSONL 的工具函数，以及依赖它们的 widget：`input-speed`、`output-speed`、`total-speed`、`session-clock`、`compaction-counter`、`cache-timer`、`block-timer`；另外给出 `getTokenMetrics`（`tokens-*`、`context-length` 等 widget 的数据源）和 `getTranscriptThinkingEffort`（`thinking-effort` 的数据源之一）的精确规则。

颜色、padding、分隔符、`\u00a0` 替换、行首 `\x1b[0m` 等由渲染器统一处理，见渲染器规格；本文只规定每个 widget `render()` 返回的字符串（`null` 表示不显示）。

## 1. 公共约定

### 1.1 渲染入口中的调用时机（`src/ccstatusline.ts` `renderMultipleLines`）

| 数据 | 计算条件 | 函数 |
|---|---|---|
| `tokenMetrics` | `data.transcript_path` 为真值（**与是否有 widget 使用无关**） | `getTokenMetrics(path)` |
| `sessionDuration` | 存在 `session-clock` 且 stdin 的 `cost.total_duration_ms` 不是有限非负数且 `transcript_path` 为真值 | `getSessionDuration(path)` |
| `speedMetrics` / `windowedSpeedMetrics` | 存在任一速度 widget 且 `transcript_path` 为真值；否则两者为 `null` | `getSpeedMetricsCollection(path, {includeSubagents: true, windowSeconds: [所有启用窗口的 widget 的窗口秒数去重]})` |
| `compactionData` | 存在 `compaction-counter`：有 `transcript_path` 时 `getCompactionStats(path)`，否则 `ZERO_COMPACTION_STATS`；无该 widget 时为 `null` | `getCompactionStats` |
| block 指标 | 每次 `block-timer` / `session-usage` / `reset-timer` 的 `render()` 内部在需要时调用（上下文中 `context.blockMetrics` 始终为 `undefined`） | `getCachedBlockMetrics()` |
| cache-timer 状态 | 每个 `cache-timer` 的 `render()` 内部各自读取 | `getTranscriptState(path)` |
| thinking effort | `thinking-effort` 的 `render()` 内部 | `getTranscriptThinkingEffort(path)` |

每个 widget 的 `render()` 只调用一次（`preRenderAllWidgets`），`null` 被当作 `""`。`settings.minimalistMode === true` 时，渲染前把每个 item 复制为 `{...item, rawValue: true}`，所以下文所有 “rawValue 为真” 的分支在 minimalist 模式下都生效（用例 `05-transcript-minimalist-01`）。

`transcript_path` 为空字符串与缺失等价（所有判断都是真值判断）。stdin 的数字字段先经 `CoercedNumberSchema`（字符串去空白后 `Number()` 有限则转数字），所以 `cost.total_duration_ms: "100"` 等价于 `100`（见 stdin 规格）。

Rust 实现可以只在有消费者时计算 `tokenMetrics`，输出不变。

### 1.2 读取 JSONL（`src/utils/jsonl-lines.ts`）

```js
function splitJsonlContent(content) {
  return content.trim().split(`\n`).filter((line) => line.length > 0);
}
function parseJsonlLine(line) {
  try { return JSON.parse(line); } catch { return null; }
}
```

- 整个文件按 UTF-8 解码（非法字节变 U+FFFD），**整体读入内存**，然后 JS `trim()`（会去掉首尾的 Unicode 空白和 U+FEFF BOM），再按 `\n` 切分，丢弃长度为 0 的行。只含空格的行保留，但 `JSON.parse` 失败后得到 `null`。`\r\n` 行尾的 `\r` 是 JSON 空白，不影响解析。
- `JSON.parse` 失败返回 `null`；成功的结果可以是任何 JSON 值（数字、数组、`null`），后续统一用可选链访问，非对象值的字段都视为 `undefined`。
- JSON 语义要求（Rust 实现须一致）：
  - 重复键以最后一个为准（serde derive 的 struct 默认会对重复字段报错，不能直接用）。
  - 字符串里的孤立代理项转义（如 `"\ud800"`）合法。Claude Code 用 `JSON.stringify` 写文件，被截断的 emoji 可能产生这种转义。serde_json 解码成 `String` 时会报错，但 `IgnoredAny` 跳过时不会。所以只能把真正需要的字段反序列化成字符串，其余字段用 `IgnoredAny` 跳过。
  - 超出范围的数字（`1e400`）在 JS 中是 `Infinity`，serde_json 解析成 `f64` 会报错（见第 11 节）。
- 语法错误（截断的行、多余字符）导致整行被丢弃。

### 1.3 时间戳解析（`new Date(x)`）

本模块的时间戳一律通过 `new Date(value)` 解析，再用 `getTime()` 得到毫秒值（`NaN` 表示无效）。Claude Code 写入的格式为 `YYYY-MM-DDTHH:mm:ss.sssZ`。实测 V8（TZ=Asia/Shanghai）：

| 输入 | 结果 |
|---|---|
| `2026-01-01T00:00:00Z` / `.123456Z` | UTC；小数秒只取前 3 位（截断） |
| `2026-01-01` | 只有日期，按 UTC 零点 |
| `2026-01-01T00:00:00` | 无时区，按**本地时间** |
| `2026-01-01T00:00:00+08:00` | 按偏移换算 |
| `2026-01-01 00:00:00Z` | 空格代替 `T` 也接受 |
| `+002026-01-01T00:00:00Z` | 扩展年份 |
| `2026-01-01T24:00:00Z` | 次日零点 |
| `2026/01/01`、`Jan 1 2026`、`2026-1-1`、`2026-02-30T00:00:00Z` | V8 的宽松解析也接受（后者变成 3 月 2 日） |

Rust 至少须支持 ES Date Time String Format（上表前 7 行）。宽松格式视为无效，这是一处已知偏差（见“仍不确定的点”）。值为 number 时 `new Date(n)` 把它当作 epoch 毫秒（截断取整，`|n| > 8.64e15` 无效）；为 `true` 时得到 1 ms。各函数对“真值”和“类型”的前置判断不同，下文分别说明。

### 1.4 JS 数字格式化

- `Number.prototype.toFixed(f)`：按 double 的**精确值**四舍五入，**恰好处在中点时进位**（取较大的 n）。Rust 的 `format!("{:.1}")` 在精确中点时取偶数，两者不同：
  - JS：`(0.25).toFixed(1) = "0.3"`，`(2.5).toFixed(0) = "3"`；Rust：`"0.2"`、`"2"`（已实测）。
  - 非精确中点两者一致：`1.45 → "1.4"`、`0.35 → "0.3"`、`0.05 → "0.1"`、`999.95 → "1000.0"`。
  - 实现建议：先用 `format!("{:.*}", f, x)` 格式化；再用 `format!("{:.1100}", x)`（会输出 double 的精确十进制展开）判断第 f+1 位是否为 `5` 且其后全为 `0`；是中点时，对正数改为向上进位的结果。
- `String(n)` / `n.toString()`：整数不带小数点；非整数使用 JS 最短往返表示。token 数正常情况下都是整数，可以用 f64 累加，输出时整数按 `{}` 打印、不带 `.0`。

### 1.5 `formatTokens`（`src/utils/format-tokens.ts`）

```js
function formatTokens(count, decimals = 1) {
  if (count >= 1e6 - 500 / 10 ** decimals) return `${(count / 1e6).toFixed(1)}M`;
  if (count >= 1000) return `${(count / 1000).toFixed(decimals)}k`;
  return count.toString();
}
```

本模块只用默认 `decimals = 1`：`>= 999950 → x.xM`，`>= 1000 → x.xk`，否则原样输出。`999949 → "999.9k"`。

### 1.6 `formatRawOrLabeledValue(item, label, value)`

`item.rawValue` 为真时返回 `value`，否则返回 `label + value`。

### 1.7 符号槽 `getSlotSymbol(item, slot)`

返回 `item.metadata?.[slot.id] ?? slot.defaultSymbol`。空字符串也是有效覆盖，表示不显示符号。所有 metadata 值在 settings schema 中都是字符串（`z.record(z.string(), z.string())`）。布尔开关一律用 `isMetadataFlagEnabled(item, key)`，即 `item.metadata?.[key] === "true"`。

## 2. Token 速度：`input-speed` / `output-speed` / `total-speed`

### 2.1 Widget

| type | label（非 rawValue） | 速度公式 |
|---|---|---|
| `input-speed` | `输入: ` | `inputTokens / 秒` |
| `output-speed` | `输出: ` | `outputTokens / 秒` |
| `total-speed` | `合计: ` | `totalTokens / 秒`（`input + output`） |

默认颜色 `cyan`，支持 rawValue 和颜色。item 字段：`rawValue`、`metadata.windowSeconds`。

```js
function renderSpeedWidgetValue(kind, item, context) {
  const metrics = getSpeedMetricsForWidget(item, context);   // 见 2.2
  if (!metrics) return null;                                 // 无 transcript_path
  const speed = calculateSpeed(kind, metrics);               // totalDurationMs === 0 → null
  return formatRawOrLabeledValue(item, config.label, formatSpeed(speed));
}
function formatSpeed(tokensPerSec) {
  if (tokensPerSec === null) return "—";                     // U+2014
  if (tokensPerSec >= 1000) return `${(tokensPerSec / 1000).toFixed(1)}k t/s`;
  return `${tokensPerSec.toFixed(1)} t/s`;
}
```

- 秒数为 `totalDurationMs / 1000`（浮点）。
- 判断 `>= 1000` 用的是 toFixed 之前的原值，所以 999.95 输出 `1000.0 t/s`，不会进入 k 分支。
- 无 `transcript_path`：`speedMetrics` 为 `null`，widget 返回 `null`。transcript 文件不存在或读取出错时得到空指标（全 0），显示 `—`。

### 2.2 窗口参数（`src/utils/speed-window.ts`）

```js
function getWidgetSpeedWindowSeconds(item) {
  const metadataValue = item.metadata?.windowSeconds;
  if (!metadataValue) return 0;                       // undefined 或 ""
  const parsed = Number.parseInt(metadataValue, 10);
  if (!Number.isFinite(parsed)) return 0;
  return clamp(trunc(parsed), 0, 120);                // 负数 → 0，>120 → 120
}
```

- `parseInt` 语义：跳过前导空白（含 Unicode 空白），可带 `+`/`-` 号，读取最长的十进制数字前缀；没有数字时为 `NaN`。例：`" 7x" → 7`，`"1e3" → 1`，`"0x10" → 0`，`"abc" → NaN → 0`。
- 结果为 0 时使用全会话平均 `context.speedMetrics`；大于 0 时使用 `context.windowedSpeedMetrics[String(w)]`。

### 2.3 指标采集（`getSpeedMetricsCollection`）

1. transcript 文件不存在时：`sessionAverage` 为空指标，每个请求的窗口也是空指标。任何异常同样返回空指标。
2. 读入主文件全部行，`collectSpeedMetricsFromLines(mainLines, ignoreSidechain = true)`。
3. `includeSubagents` 恒为 true：从主文件行收集被引用的 agentId（2.4），找到对应的子代理文件，逐个 `collectSpeedMetricsFromLines(lines, ignoreSidechain = false)`。单个子代理文件读取失败时跳过该文件。
4. 合并：`requests` 直接拼接，`latestTimestampMs` 取所有文件中的最大值。
5. 全会话：`buildSpeedMetrics(combined)`；每个窗口 w：`buildSpeedMetrics(combined, w)`。

`collectSpeedMetricsFromLines` 对每行的处理：

```js
const data = parseJsonlLine(line);
if (!data || data.isApiErrorMessage) continue;            // 真值判断
if (ignoreSidechain && data.isSidechain === true) continue;
const entryTimestamp = parseTimestamp(data.timestamp);    // !value → null；new Date 无效 → null
if (entryTimestamp) latestTimestampMs = max(latestTimestampMs, ts);   // 任何 type 都计入
if (data.type === "user" && entryTimestamp) { lastUserTimestamp = entryTimestamp; continue; }
if (data.type === "assistant" && data.message?.usage) {
  const inputTokens = data.message.usage.input_tokens || 0;
  const outputTokens = data.message.usage.output_tokens || 0;
  let interval = null;
  if (entryTimestamp && lastUserTimestamp) {
    const startMs = lastUserTimestamp.getTime(), endMs = entryTimestamp.getTime();
    if (endMs > startMs) interval = { startMs, endMs };
  }
  requests.push({ inputTokens, outputTokens,
    assistantTimestampMs: entryTimestamp ? entryTimestamp.getTime() : null, interval });
}
```

要点：
- **不按 `message.id` / `requestId` 去重**。Claude Code 会把一条 API 响应的每个 content block 写成一行 assistant，各行带相同的 usage，这些行都会被重复计数，它们的区间也会重叠。
- `lastUserTimestamp` 在 assistant 之后不会清空。任何带有效时间戳的 `type:"user"` 行都会更新它，包括 tool_result 行。没有时间戳的 user 行不更新。
- 主文件中 `isSidechain === true` 的行完全忽略，包括它们的时间戳。子代理文件不做这项过滤。
- `usage` 只需为真值。非 number 的 token 值在 JS 中会走字符串拼接；Rust 按 0 处理即可（偏差，见“仍不确定的点”）。

`buildSpeedMetrics(collected, windowSeconds?)`：

```js
// 无窗口：选中全部 requests，区间不裁剪
// 有窗口 w（>0）：
if (collected.latestTimestampMs === null) return empty;
windowEndMs = collected.latestTimestampMs;
windowStartMs = windowEndMs - w * 1000;
selected = requests.filter(r => r.assistantTimestampMs !== null
                             && r.assistantTimestampMs >= windowStartMs
                             && r.assistantTimestampMs <= windowEndMs);
for r of selected:
  input += r.inputTokens; output += r.outputTokens;
  if (!r.interval) continue;
  if (无窗口) intervals.push(r.interval)
  else { s = max(r.interval.startMs, windowStartMs); e = min(r.interval.endMs, windowEndMs);
         if (e > s) intervals.push({s, e}) }
merged = mergeIntervals(intervals)   // 按 start 升序（稳定排序），cur.start <= last.end 即合并（端点相接也合并）
totalDurationMs = Σ(end - start)
totalTokens = input + output
```

窗口终点是**所有未被跳过的行**中的最大时间戳，包括 system、progress 和无 usage 的 assistant 行，不一定是最后一个请求的时间。

### 2.4 子代理 transcript 的发现

```js
function collectAgentIds(value, agentIds) {
  if (!value || typeof value !== "object") return;
  if (Array.isArray(value)) { for (const item of value) collectAgentIds(item, agentIds); return; }
  for (const [key, nestedValue] of Object.entries(value)) {
    if (key === "agentId" && typeof nestedValue === "string" && nestedValue.trim() !== "") {
      agentIds.add(nestedValue);   // 原样加入（不 trim）
      continue;
    }
    collectAgentIds(nestedValue, agentIds);   // 包括 key === "agentId" 但值不是有效字符串的情况
  }
}
```

- 递归遍历主文件**每一行**（包括 sidechain 行和 API 错误行），收集任意深度上键名为 `agentId`、值为非空白字符串的值。
- 没有引用任何 agentId 时，不查找子代理文件。
- 候选目录按以下顺序：`dirname(transcript)/subagents` 和 `dirname(transcript)/<stem>/subagents`，其中 stem 是去掉最后一个扩展名的文件名（`path.parse(p).name`，与 Rust `Path::file_stem` 一致）。
- 目录不存在时跳过；`readdirSync(withFileTypes)` 出错时跳过该目录。
- 只接受 `dirent.isFile()` 的条目（符号链接不算），文件名须匹配 `^agent-(.+)\.jsonl$`（`.+` 是贪婪匹配，`agent-a.b.jsonl` 的 id 为 `a.b`），且 id 在引用集合中。
- 按完整路径去重；两个目录中的同名文件路径不同，会都被计入。readdir 的顺序不影响结果。

### 2.5 用例

`05-transcript-speed-01` 到 `10`、`05-transcript-minimalist-01`。

## 3. 会话时钟 `session-clock`（`src/widgets/SessionClock.ts`）

默认颜色 `yellow`，支持 rawValue，label 为 `会话: `。

```js
const durationMs = context.data?.cost?.total_duration_ms;
if (typeof durationMs === "number" && Number.isFinite(durationMs) && durationMs >= 0) {
  const formatted = formatDurationFromMs(durationMs);   // 中文
  return item.rawValue ? formatted : `会话: ${formatted}`;
}
const duration = context.sessionDuration ?? "0分";      // 来自 transcript，英文格式！
return item.rawValue ? duration : `会话: ${duration}`;
```

`formatDurationFromMs`：`totalMinutes = floor(ms / 60000)`；`< 1` 时为 `<1分`；否则 `h = floor(totalMinutes / 60)`，`m = totalMinutes % 60`；`h == 0` 时为 `{m}分`，`m == 0` 时为 `{h}时`，否则为 `{h}时 {m}分`。不换算成天（`90061000 → 25时 1分`）。

`getSessionDuration(path)`（`jsonl-metrics.ts`）：返回值是**英文**格式，原版就是中英混排：
- 文件不存在、没有行或出现异常时返回 `null`，最终显示 `0分`。
- first：从第一行往后，取第一个 `parseJsonlLine(line)?.timestamp` 为**真值**的行，值为 `new Date(timestamp)`。
- last：从最后一行往前，按同样规则取第一个。
- first 或 last 为 `null`（找不到这样的行）时返回 `null`。**Invalid Date 也是真值，会继续往下计算。**
- `totalMinutes = floor((last - first) / 60000)`：
  - `< 1` 时为 `<1m`，包括负时长。
  - 否则 `h == 0` 时为 `{m}m`，`m == 0` 时为 `{h}hr`，其他情况为 `{h}hr {m}m`。
  - 任一时间无效时得到 NaN：`NaN < 1` 为 false，所以输出 `NaNhr NaNm`（用例 13）。

用例：`05-transcript-sessionclock-01` 到 `13`。

## 4. 压缩计数 `compaction-counter`

### 4.1 统计（`src/utils/compaction.ts`）

逐行解析，满足 `type === "system" && subtype === "compact_boundary" && isSidechain !== true` 的行计入：

```js
stats.count += 1;
const meta = record.compactMetadata;  const m = (typeof meta === "object" && meta !== null) ? meta : null;
trigger === "auto" → byTrigger.auto++ ; === "manual" → manual++ ; 其他（含缺失、"AUTO"）→ unknown++
if (typeof m?.preTokens === "number" && typeof m?.postTokens === "number") {
  const reclaimed = pre - post;
  if (Number.isFinite(reclaimed)) stats.tokensReclaimed += Math.max(0, reclaimed);
}
```

文件不存在或读取异常时返回全零统计（`count 0, auto/manual/unknown 0, tokensReclaimed 0`）。

### 4.2 渲染（`src/widgets/CompactionCounter.ts`）

默认颜色 `yellow`，**不支持 rawValue**（不读 `item.rawValue`，minimalist 模式也不影响），支持颜色。

metadata：

| 键 | 取值 | 默认 |
|---|---|---|
| `metric` | `count` / `auto` / `manual` / `unknown` / `reclaimed`；其他值回落 `count` | `count` |
| `format` | `icon-space-number` / `text-and-number` / `number`；其他值回落默认 | `icon-space-number` |
| `nerdFont` | `"true"` 且 format 为默认值时，图标改用 U+F021 `` | 图标 `↻` U+21BB |
| `showTriggers` | `"true"` | 关 |
| `showReclaimed` | `"true"` | 关 |
| `hideZero` | `"true"` | 关 |
| `symbolReclaimed` | 任意字符串（空字符串表示无符号） | `↓` |

```js
render(item, context) {
  const data = context.compactionData ?? ZERO;
  const metric = getMetric(item);
  if (metric !== "count") {
    const value = { auto, manual, unknown, reclaimed: tokensReclaimed }[metric];
    if (value === 0 && hideZero) return null;
    return metric === "reclaimed" ? formatTokens(value) : String(value);   // 忽略 format/showTriggers/showReclaimed
  }
  if (data.count === 0 && hideZero) return null;
  let out = format === "icon-space-number" ? `${icon} ${count}`
          : format === "text-and-number"   ? `压缩次数: ${count}`
          : String(count);
  if (showTriggers) out += 后缀1;   // 依次拼接 `${auto} auto`、`${manual} manual`、`${unknown} unknown`（跳过 0），用 ", " 连接；
                                   // 非空时为 ` (${parts})`，全为 0 时为 ""
  if (showReclaimed && tokensReclaimed > 0)
    out += symbol.length > 0 ? ` ${symbol}${formatTokens(r)}` : ` ${formatTokens(r)}`;
  return out;
}
```

用例：`05-transcript-compaction-01` 到 `07`。

## 5. 缓存计时器 `cache-timer`（`src/widgets/CacheTimer.ts`）

默认颜色 `brightCyan`，支持 rawValue，label 为 `缓存: `。

### 5.1 metadata

| 键 | 含义 | 默认 |
|---|---|---|
| `ttlSeconds` | `parseInt(raw, 10)` 为有限值且 `> 5` 时采用，否则用 300（键缺失、`""`、`"5"` 都得到 300） | 300 |
| `hideWhenEmpty` | `"true"` 时，“无数据”状态返回 `null` | 关 |
| `symbolHot` | 工作中符号 | `🔥` U+1F525 |
| `symbolFresh` | 剩余比例 > 0.5 | `🟢` U+1F7E2 |
| `symbolDraining` | 剩余比例 > 0.2 | `🟡` U+1F7E1 |
| `symbolUrgent` | 其余剩余为正的情况 | `🔴` U+1F534 |
| `symbolCold` | 剩余 <= 0 | `❄️`（U+2744 U+FE0F） |

### 5.2 transcript 尾部扫描

```js
getTranscriptState(path):
  for (bytes = 32768; ; bytes *= 2) {
    tail = readFileTail(path, bytes);          // open, fstat.size, 读最后 min(bytes,size) 字节, UTF-8 解码（截断的多字节字符变 U+FFFD）
    if (!tail || tail.text.length === 0) return { isWorking: false, lastAssistant: null };  // 打不开或读不了（含 ENOENT、目录）、空文件
    state = scanTailForState(tail.text);
    if (state) return state;
    if (tail.isComplete) return { isWorking: false, lastAssistant: null };   // readSize === size
  }

scanTailForState(text):
  lines = text.split("\n").reverse(); turnFinished = false;
  for line of lines:
    trimmed = line.trim(); if (!trimmed) continue;
    try {
      entry = JSON.parse(trimmed);                       // 失败（含被截断的第一行片段）→ continue
      if (entry.isSidechain === true) continue;          // entry 为 null 时抛 TypeError，同样 continue
      if (entry.type === "assistant") {
        turnFinished = true;
        if (entry.isApiErrorMessage !== true && hasCacheActivity(entry) && entry.timestamp) {
          parsed = new Date(entry.timestamp);
          if (valid) return { isWorking: false, lastAssistant: parsed };
        }
        continue;
      }
      if (entry.type === "user" && !turnFinished) return { isWorking: true };
    } catch { continue; }
  return null;

hasCacheActivity(entry):
  usage = entry.message?.usage;  if (!usage) return true;
  return (usage.cache_read_input_tokens ?? 0) + (usage.cache_creation_input_tokens ?? 0) > 0;
```

每次扩大读取范围后都会**从头重新扫描整段尾部**。扫描时 system、summary 等其他 type 的行都被忽略。

### 5.3 渲染

```js
if (!transcript_path) return hideWhenEmpty ? null : label + loc("n/a");
state = getTranscriptState(path);
if (state.isWorking) return label + withGlyph(symbolHot, loc("HOT"));
if (!state.lastAssistant) return hideWhenEmpty ? null : label + loc("n/a");
remaining = ttl - 5 - (Date.now() - lastAssistant) / 1000;     // 浮点秒
glyph = remaining <= 0 ? symbolCold
      : (pct = remaining / (ttl - 5)) > 0.5 ? symbolFresh : pct > 0.2 ? symbolDraining : symbolUrgent;
text = remaining <= 0 ? "COLD" : `${floor(remaining / 60)}:${pad2(floor(remaining % 60))}`;
return label + withGlyph(glyph, loc(text));
```

- 上面的 `label + x` 实际是 `formatRawOrLabeledValue(item, "缓存: ", x)`。
- `withGlyph(s, t)`：`s` 非空时为 `s + " " + t`，否则为 `t`。
- `loc(v)`：rawValue 为真时原样返回；否则 `HOT → 工作中`、`COLD → 已过期`、`n/a → 无数据`，倒计时文本不变。
- 分钟数可以超过 59（TTL 3600 时为 `59:44`）。时间戳在未来时，剩余时间会超过 TTL。

用例：`05-transcript-cachetimer-01` 到 `10`（08、09、10 依赖当前时间，标记为 volatile）。

## 6. 时段计时器 `block-timer`（`src/widgets/BlockTimer.ts`）

默认颜色 `yellow`，支持 rawValue。metadata：
- `display`：`progress`（32 格）或 `progress-short`（16 格）为进度条模式；`slider`、`slider-only`、缺失和其他值都按时间模式渲染。
- `invert`：`"true"` 时，进度条模式显示剩余比例。
- `compact`：`"true"` 时，时间模式使用紧凑格式。

```js
const usageData = context.usageData ?? {};
const window = resolveUsageWindowWithFallback(usageData, undefined);
if (!window) {
  if (progress) return fmt(item, "时段 ", `[${"░".repeat(w)}] 0.0%`);
  return fmt(item, "时段: ", compact ? "0时" : "0时 0分");     // 注意不是 formatUsageDuration(0)
}
if (progress) {
  const percent = inverted ? window.remainingPercent : window.elapsedPercent;
  const filled = Math.floor(clamp(percent, 0, 100) / 100 * w);
  return fmt(item, "时段 ", `[${"█".repeat(filled)}${"░".repeat(w - filled)}] ${percent.toFixed(1)}%`);
}
return fmt(item, "时段: ", formatUsageDuration(window.elapsedMs, compact));
```

- `fmt` 即 `formatRawOrLabeledValue`。进度条模式的 label 为 `时段 `，不带冒号。
- `formatUsageDuration(ms, compact, useDays = true)`：
  - `ms = max(0, ms)`，`totalHours = floor(ms / 3600000)`，`m = floor(ms % 3600000 / 60000)`，`d = floor(totalHours / 24)`，`h = totalHours % 24`。
  - 依次取 `{d}天`、`{h}时`、`{m}分` 中值大于 0 的部分；`compact` 时直接相连，否则用空格连接；全部为 0 时输出 `0分`。
- 窗口计算（`src/utils/usage-windows.ts`）：
  1. `usageData.sessionResetAt` 用 `Date.parse` 解析，有效时：`buildUsageWindow(resetAtMs, now, 5h)`。
  2. 否则调用 `getCachedBlockMetrics()`（第 7 节），结果非空时：`buildUsageWindow(startTime + 5h, now, 5h)`。
  3. 都没有时返回 `null`。
- `buildUsageWindow(resetAt, now, dur)`：
  - `start = resetAt - dur`，`elapsed = clamp(now - start, 0, dur)`。
  - `elapsedPercent = elapsed / dur * 100`，`remainingPercent = 100 - elapsedPercent`。
- `usageData` 的来源（详见用量规格）：
  - 首选 stdin 的 `rate_limits.five_hour.resets_at`（epoch 秒，经 `new Date(s * 1000).toISOString()` 转换）。
  - 缺失时走用量 API。block-timer 的需求带 `suppressFetchError`，API 出错（包括没有凭证）时不显示错误，直接回退到 block 指标。

用例：`05-transcript-blocktimer-01` 到 `07`（04、05、07 依赖当前时间，标记为 volatile）。

## 7. 5 小时 block 推算与缓存（`jsonl-blocks.ts`、`jsonl-cache.ts`）

### 7.1 配置目录

`getClaudeConfigDir()`（claude-settings 规格）：
- `CLAUDE_CONFIG_DIR` 非空时取 `path.resolve` 后的路径。路径存在且是目录，或路径不存在时，使用该路径；路径存在但不是目录，或 stat 出错时，使用 `$HOME/.claude`。
- 未设置时使用 `$HOME/.claude`。

### 7.2 缓存文件

- 路径：`$HOME/.cache/ccstatusline/block-cache-<hex>.json`，`hex = sha256(path.resolve(configDir)) 的十六进制小写前 16 位`。`$HOME` 取自 `os.homedir()`，不受 `CLAUDE_CONFIG_DIR` 影响。
- 内容是紧凑 JSON：`{"startTime":"2026-01-01T09:00:00.000Z","configDir":"/abs/path"}`，其中 `startTime` 为 `toISOString()` 格式。
- 读取时的校验：`startTime` 须为字符串；`configDir` 须为字符串且与当前规范化配置目录完全相等；`new Date(startTime)` 须有效。任一项不满足（或 JSON 错误）都按“无缓存”处理。
- 不使用锁，只有一个有效期：`now <= startTime + 5h` 时直接返回 `{startTime, lastActivity: now}`，不扫描文件。
- 过期或无效时调用 `getBlockMetrics()` 重新扫描。结果非空时写入缓存（目录不存在则递归创建，写入失败忽略）；结果为空时**不写入**，也不删除旧文件。

### 7.3 扫描算法 `findMostRecentBlockStartTime(configDir, 5)`

1. **文件集合**：`tinyglobby.globSync([`${configDir}/projects/**/*.jsonl`], {absolute: true})`。
   - 默认 `dot: false`，`projects` 之下以 `.` 开头的目录和文件都不匹配。
   - 只匹配普通文件，跟随符号链接。
   - `**` 可以匹配零层目录。
   - configDir 中的 glob 元字符没有转义（原版缺陷）。
   - 没有文件时返回 `null`。
2. 对每个文件 `statSync` 取 mtime（任一文件出错会导致整个函数抛异常，最终返回 `null`），按 mtime 降序排序。
3. 依次尝试回看窗口 10h、20h、48h：
   - 取 mtime 不早于 `now - 回看时长` 的文件（排好序后遇到第一个更早的就停止），读取**整个文件**中的全部时间戳（规则见下）。没有时间戳时，换下一个回看窗口重试。
   - 时间戳降序排序。第一次得到 mostRecent 时，若 `now - mostRecent > 5h`，直接返回 `null`。
   - `continuousWorkStart` 从 mostRecent 开始，沿降序向更早的时间戳推进。相邻两个时间戳的间隔 `>= 5h` 时记为找到断点并停止；否则把 `continuousWorkStart` 更新为当前时间戳。
   - 找到断点，或已经是 48h 窗口时，结束循环；否则用更长的回看窗口**重新读取所有文件**再算一遍。
4. 取时间戳 `>= continuousWorkStart`，按升序划分 block：
   - 当前没有 block，或时间戳 `> currentBlockEnd`（严格大于）时，开启新 block：`start = floorToHour(ts)`（UTC 整点，`setUTCMinutes(0, 0, 0)`），`end = start + 5h`。
5. 找到第一个满足 `start <= now <= end` 且其中有活动（任一时间戳落在 `[start, end]`）的 block，返回 `{startTime: start, lastActivity: mostRecent}`；找不到时返回 `null`。

时间戳提取规则（`getAllTimestampsFromFile`）：逐行解析，要求 `message.usage` 为真值、`usage.input_tokens` 和 `usage.output_tokens` 都是 number、`isSidechain !== true`、`timestamp` 是字符串且 `new Date` 有效。文件读取异常时该文件没有时间戳。

## 8. Token 统计 `getTokenMetrics`（`jsonl-metrics.ts`）

结果 `{inputTokens, outputTokens, cachedTokens, cacheReadTokens, cacheCreationTokens, totalTokens, contextLength}`。文件不存在或出现异常时全部为 0（不是 `null`），所以 `tokens-*` widget 会显示 `0`。

```js
parsedEntries = 所有 data?.message?.usage 为真值的行（按文件顺序）;
hasStopReasonField = parsedEntries 中任一项 Object.hasOwn(data.message, "stop_reason");
entriesToCount = hasStopReasonField
  ? parsedEntries.filter((d, i) => Boolean(d.message?.stop_reason)
                                 || (d.message?.stop_reason === null && i === parsedEntries.length - 1))
  : parsedEntries;
for d of entriesToCount:
  input += usage.input_tokens || 0;  output += usage.output_tokens || 0;
  cacheRead += usage.cache_read_input_tokens ?? 0;  cacheCreation += usage.cache_creation_input_tokens ?? 0;
  if (d.isSidechain !== true && d.timestamp && !d.isApiErrorMessage) {
    t = new Date(d.timestamp);
    if (!mostRecent || t > mostRecent) { mostRecent = t; mostRecentEntry = d; }
  }
contextLength = mostRecentEntry ? (u.input_tokens || 0) + (u.cache_read_input_tokens ?? 0) + (u.cache_creation_input_tokens ?? 0) : 0;
cachedTokens = cacheRead + cacheCreation;  totalTokens = input + output + cachedTokens;
```

- 同样不去重，sidechain 行和 API 错误行的 token 都计入总数，只是不参与 `contextLength` 的选取。
- 存在 `stop_reason` 字段时：缺少该字段的条目被排除；`stop_reason === null` 的条目只有在它是**最后一个带 usage 的条目**时才计入。
- mostRecent 比较的是数值，且须严格大于，时间相同时保留先出现的条目。
- 如果第一个候选条目的时间戳无效（Invalid Date 是真值对象），它会一直占据 mostRecent，因为之后任何 `t > NaN` 都为 false。Rust 用 `Option<f64>` 存 NaN 即可模拟。

用例：`05-transcript-tokens-01`、`02`（通过 `tokens-input/output/cached/total`、`context-length` 观察；stdin 不带 `context_window`）。

## 9. Thinking effort（`jsonl-metadata.ts`）

`getTranscriptThinkingEffort(path)`：读取整个文件（同步），**从最后一行往前**扫描：

```js
entry = parseJsonlLine(line);
if (typeof entry?.message?.content !== "string") continue;          // content 为数组的行忽略
visible = getVisibleText(entry.message.content).trim();             // 去除 ANSI 转义（CSI/OSC/ESC+字符/C1），见 ansi 规格
if (visible.startsWith("<local-command-stdout>Set effort level to ")) {
  m = /^<local-command-stdout>Set effort level to ([a-zA-Z0-9-]+)\b/i.exec(visible);
  if (m) return normalizeThinkingEffort(m[1]);
}
if (!visible.startsWith("<local-command-stdout>Set model to ")) continue;
m = /^<local-command-stdout>Set model to[\s\S]*? with ([a-zA-Z0-9-]+) effort<\/local-command-stdout>$/i.exec(visible);
return normalizeThinkingEffort(m?.[1]);      // 不匹配时返回 undefined，并停止扫描
```

- `\b` 是 ASCII 词边界（`[A-Za-z0-9_]`）。Rust 须写成 `(?-u:\b)`；`high_x` 整体匹配失败。
- 前缀判断区分大小写。正则带 `/i`，但前缀已经限定了大小写。
- 文件读取异常时返回 `undefined`。

`normalizeThinkingEffort(v)`：
- `v` 为假值时返回 `undefined`。
- 小写化后在 `low/medium/high/xhigh/max` 中时返回 `{value, known: true}`。
- 否则若满足“长度 2 到 20、只含 `[a-z0-9-]`、至少一个非 `-` 字符”（原正则 `/^(?=.*[a-z0-9])[a-z0-9-]{2,20}$/`，Rust regex 不支持前瞻，需要手写）时返回 `{value, known: false}`。
- 其他情况返回 `undefined`。

`thinking-effort` widget：
- stdin 的 `effort.level` 优先。
- 其次用本函数的结果。为 `undefined` 时回退 Claude settings 中的 `effortLevel`，再没有时显示 `default`。
- 未知级别显示为 `value?`。

完整规则见 widget 规格；用例：`05-transcript-effort-01` 到 `04`。

## 10. 外部依赖汇总

| 类型 | 内容 |
|---|---|
| 读文件 | `transcript_path`：tokenMetrics、sessionDuration、speed、compaction、effort 各自**完整读入一次**；cache-timer 只读尾部（32 KiB 起，每次翻倍） |
| 读目录 | `dirname(transcript)/subagents`、`dirname(transcript)/<stem>/subagents`（readdir），以及其中被引用的 `agent-<id>.jsonl` 全文 |
| glob | `<configDir>/projects/**/*.jsonl`，并 stat 每个匹配的文件；mtime 在 48h 内的文件可能被完整读取多达 3 次 |
| 缓存 | `$HOME/.cache/ccstatusline/block-cache-<sha16>.json`，读写都无锁；有效期到 block 结束；写入失败静默忽略 |
| 环境变量 | `HOME`、`CLAUDE_CONFIG_DIR`；`TZ` 影响无时区时间戳的解析 |
| 当前时间 | cache-timer 剩余时间、block 推算与窗口、block-cache 有效期 |
| 命令 / 网络 | 本模块本身没有；block-timer 在 stdin 不含 `resets_at` 时会触发用量 API（见用量规格） |
| 后台进程 | 无 |

## 11. 内存与实现建议

原版的做法：
- 每次渲染都把 transcript **整体读成一个 JS 字符串**（UTF-16，约为文件大小的 2 倍），再 split 出所有行，各函数各自重复一遍。有 `transcript_path` 时 `getTokenMetrics` 必定执行。
- 速度统计对主文件每行 `JSON.parse` 两次（收集 agentId 一次，统计一次）。
- `getTokenMetrics` 会保存所有带 usage 的已解析对象。
- 没有任何基于偏移量的增量缓存。
- block 推算会同步读取近 48h 修改过的所有项目 JSONL，最多读 3 遍。
- 只有 cache-timer 读取有界的尾部数据。

Rust 实现：
1. **单次流式扫描**：用 `BufReader` 和一个可复用的行缓冲逐行读取 transcript，一遍同时算出所需的所有聚合，即 token 统计、首尾时间戳、速度请求、压缩统计、agentId 集合和最后一条决定性 effort 记录。只为有消费者的数据计算。
2. 解析时只取需要的字段（`type`、`subtype`、`isSidechain`、`isApiErrorMessage`、`timestamp`、`message.{usage,stop_reason,content}`、`compactMetadata`），其余用 `IgnoredAny` 跳过，以免分配完整的 `Value` 树。须满足 1.2 节的 JSON 语义：重复键以最后一个为准，孤立代理项要能容忍。
3. agentId 需要遍历任意深度。可以先用子串 `"agentId"` 预筛，只对命中的行做递归遍历（键名用 `\u` 转义写成的情况会漏掉，概率可以忽略）；也可以写一个不分配内存的自定义 Visitor。
4. 速度窗口最多 120 秒，而且 `latestTimestampMs` 单调不减。因此可以随时丢弃 `assistantTimestampMs < 当前已见最大时间戳 - 120s` 的请求，它们不会落进任何窗口，这样窗口数据保持有界。全会话平均只需要合并后的区间和 token 总和：区间用有序结构增量合并，只保存互不相交的区间。
5. `getTokenMetrics` 的 `stop_reason` 规则可以流式处理：分别维护“全部条目”和“stop_reason 为真值的条目”两套累加器和 mostRecent，并记住最后一个带 usage 的条目；扫描结束后按 `hasStopReasonField` 和最后一条是否为 `null` 选定结果。
6. 首尾时间戳：first 取第一个真值时间戳，last 不断用最新出现的真值时间戳覆盖。
7. cache-timer 直接照搬“尾部 32 KiB，不够就翻倍”的算法，内存有界，结果与原版一致。
8. block 推算：每个文件只读一次，按文件缓存时间戳列表（只保存 i64）；各回看窗口再按 mtime 过滤。
9. 可选的进一步优化：transcript 只会追加，可以按 `(path, size, mtime)` 持久化扫描状态，从上次的偏移量继续扫描。须保存的状态包括 `lastUserTimestamp`、未闭合的累加器、最后一条带 usage 的条目和窗口请求。这会增加复杂度，在单次流式扫描的性能不够时再考虑。

## 12. 覆盖的 src 模块

- `src/utils/jsonl-lines.ts`
- `src/utils/jsonl-blocks.ts`
- `src/utils/jsonl-cache.ts`
- `src/utils/jsonl-metrics.ts`（`getSessionDuration`、`getTokenMetrics`、`getSpeedMetricsCollection` 及辅助函数）
- `src/utils/jsonl-metadata.ts`
- `src/utils/jsonl.ts`（只做聚合 init）
- `src/utils/speed-metrics.ts`
- `src/utils/speed-window.ts`
- `src/widgets/shared/speed-widget.tsx`（只看渲染部分；`SpeedWindowEditor`、`getSpeedWidgetEditorDisplay` 和 keybinds 属于 TUI，忽略）
- `src/widgets/InputSpeed.ts`、`OutputSpeed.ts`、`TotalSpeed.ts`
- `src/utils/compaction.ts`
- `src/widgets/CompactionCounter.ts`（`getEditorDisplay`、`handleEditorAction`、`getCustomKeybinds`、`renderEditor` 属于 TUI，忽略）
- `src/widgets/CacheTimer.ts`（`cycleTtl`、`formatTtlLabel`、编辑器方法忽略）
- `src/widgets/BlockTimer.ts`（编辑器方法忽略）
- `src/widgets/SessionClock.ts`

为说明行为而引用、但由其他规格负责的模块：
- `src/utils/usage-windows.ts`（`resolveUsageWindowWithFallback`、`buildUsageWindow`、`formatUsageDuration`）
- `src/widgets/shared/usage-display.ts`
- `src/utils/usage-prefetch.ts`
- `src/utils/format-tokens.ts`
- `src/widgets/shared/symbol-override.tsx`（`getSlotSymbol`）
- `src/widgets/shared/raw-or-labeled.ts`
- `src/utils/ansi.ts`（`getVisibleText`）
- `src/utils/claude-settings.ts`（`getClaudeConfigDir`）
- `src/widgets/ThinkingEffort.ts`
- `src/types/StatusJSON.ts`（`CoercedNumberSchema`）

## 13. 仍不确定的点

1. **宽松日期格式**：V8 对非 ISO 字符串（`2026/01/01`、`Jan 1 2026`、`2026-02-30T...` 等）的宽松解析没有完整复刻，Rust 计划把它们视为无效。Claude Code 只写 ISO-8601 `Z` 格式，实际影响应为零。
2. **非 number 的 token 字段**：JS 的 `x || 0` 遇到字符串会做字符串拼接，结果没有意义；Rust 计划把非 number 当作 0。
3. **超大数字**：`1e400` 在 JS 中是 `Infinity`，用于 `preTokens` 时 reclaimed 不是有限值，会被跳过。serde_json 解析成 f64 会报错并丢掉整行，进而改变 count。需要对这些数字字段用宽松的数字解析，或接受这一偏差。
4. **readdir 顺序与浮点求和**：token 都是整数，求和结果与顺序无关；如果出现非整数 token，浮点求和的顺序可能导致末位差异。这一点没有验证。
5. **尾部片段被误解析**：cache-timer 尾部读取的第一行是被截断的片段，理论上可能恰好是合法 JSON，概率极低。照搬算法即可保持一致。
6. **volatile 用例与时间秒数**：volatile 用例（cachetimer-08/09/10、blocktimer-04/05/07）的输出会随运行时刻变化，比较时只能核对格式和大致数值。其中 cachetimer-10 在不同运行中出现过 `0:33` 和 `0:34`。
7. **block-cache 文件损坏**：缓存文件写入非原子（`writeFileSync` 直接覆盖），并发读到半截时当作“无缓存”处理，Rust 版建议同样容错。是否需要原子写（先写临时文件再 rename）属于实现选择，不影响输出。
