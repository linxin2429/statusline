# 06 用量与重置计时

本文描述 ccstatusline-zh 2.2.25 中与 Claude 订阅用量相关的取数、缓存和渲染逻辑，目标是让 Rust 实现输出逐字节一致。原版运行在 Node 24（ICU 78.3、CLDR 48、tzdata 2026b），所有 `Intl` 行为以此为准。

## 1. 范围

| widget `type` | 原版类 | 默认颜色 | 标签（非 rawValue） |
| --- | --- | --- | --- |
| `session-usage` | `SessionUsageWidget` | `brightBlue` | `会话: ` |
| `weekly-usage` | `WeeklyUsageWidget` | `brightBlue` | `周用量: ` |
| `weekly-sonnet-usage` | `WeeklySonnetUsageWidget` | `brightBlue` | `周 Sonnet: ` |
| `weekly-opus-usage` | `WeeklyOpusUsageWidget` | `brightBlue` | `周 Opus: ` |
| `extra-usage-utilization` | `ExtraUsageUtilizationWidget` | `green` | `超额: ` |
| `extra-usage-remaining` | `ExtraUsageRemainingWidget` | `green` | `超额剩余: ` |
| `extra-usage-used` | `ExtraUsageUsedWidget` | `green` | `超额已用: ` |
| `reset-timer` | `BlockResetTimerWidget` | `brightBlue` | `重置: `（进度条模式 `重置 `） |
| `weekly-reset-timer` | `WeeklyResetTimerWidget` | `brightBlue` | `周重置: `（进度条模式 `周重置 `） |

`block-timer`（`BlockTimerWidget`）的渲染不在本文范围，但它参与本文的用量预取（见 3.2），并和 `reset-timer` 共用 5 小时窗口回退逻辑（见 6.1）。

所有 widget 都 `supportsRawValue() = true`、`supportsColors() = true`。颜色、背景、粗体、padding、分隔符由通用渲染器处理，本文 widget 只返回纯文本或 `null`（`null` 表示不显示该 widget）。

忽略的方法：`getEditorDisplay`、`handleEditorAction`、`getCustomKeybinds`、`renderEditor`、`getDescription`、`getDisplayName`、`getCategory` 以及 `render` 中 `context.isPreview === true` 的分支都只服务 TUI，Rust 实现不需要。`src/utils/locales.ts`、`src/utils/timezones.ts` 中的选项列表、模糊搜索函数（`getLocaleOptions`、`filterLocaleOptions`、`getTimezoneOptions`、`filterTimezoneOptions` 等）同样只服务 TUI 编辑器；渲染路径只用到常量 `DEFAULT_RESET_LOCALE = "en-US"`。

## 2. 数据流

```mermaid
flowchart TD
    A[stdin rate_limits] --> B[extractUsageDataFromRateLimits]
    B --> C{widget 需要的字段都有?}
    C -->|是| R[usageData = rateLimitsData]
    C -->|否| D[fetchUsageData requiredFields=缺失字段]
    D --> E{usage.json 新鲜且满足?}
    E -->|是| M
    E -->|否| F{有 token?}
    F -->|否| S[陈旧缓存或 no-credentials]
    F -->|是| G{usage.lock 有效?}
    G -->|是| S2[陈旧缓存或锁中的 error]
    G -->|否| H[写锁 → HTTPS GET /api/oauth/usage]
    H --> M[apiData]
    S --> M
    S2 --> M
    M --> N{apiData.error 且全部缺失需求可抑制?}
    N -->|是| R
    N -->|否| O[mergeUsageData: rate_limits 覆盖 apiData]
    O --> R2[usageData]
```

`usageData` 在渲染开始前计算一次（`renderMultipleLines` 中 `prefetchUsageDataIfNeeded(lines, data)`），放入 `context.usageData`；`context.blockMetrics` 在主渲染中从不设置（始终 `undefined`）。整个过程同步阻塞在渲染路径上，没有后台刷新进程。

## 3. 输入

### 3.1 stdin 字段

只用到 `rate_limits`。`StatusJSONSchema` 对它的校验：

```js
var CoercedNumberSchema = z.preprocess((value) => {
  if (typeof value !== "string") return value;
  const trimmed = value.trim();
  if (trimmed.length === 0) return value;
  const parsed = Number(trimmed);
  return Number.isFinite(parsed) ? parsed : value;
}, z.number());
var RateLimitPeriodSchema = z.object({
  used_percentage: CoercedNumberSchema.nullable().optional(),
  resets_at: CoercedNumberSchema.nullable().optional()
});
rate_limits: z.object({
  five_hour: RateLimitPeriodSchema.optional(),
  seven_day: RateLimitPeriodSchema.optional(),
  seven_day_sonnet: RateLimitPeriodSchema.nullable().optional(),
  seven_day_opus: RateLimitPeriodSchema.nullable().optional()
}).nullable().optional()
```

- 数字字段接受 JSON 数字，或去掉首尾空白后能被 JS `Number()` 解析为有限数的字符串（如 `" -5 "`、`"4102444800"`、`"0x10"`、`"1e3"`）。其他值使校验失败，整个进程打印 `Invalid status JSON format:` 到 stderr 并退出 1（通用逻辑，见 01 规格）。
- `five_hour`、`seven_day` 不接受 `null`；`seven_day_sonnet`、`seven_day_opus` 接受 `null`。

转换（`extractUsageDataFromRateLimits`）：

```js
const sessionUsage = rateLimits.five_hour?.used_percentage ?? undefined;
const sessionResetAt = epochSecondsToIsoString(rateLimits.five_hour?.resets_at);
const weeklyUsage = rateLimits.seven_day?.used_percentage ?? undefined;
const weeklyResetAt = epochSecondsToIsoString(rateLimits.seven_day?.resets_at);
const weeklySonnetUsage = rateLimits.seven_day_sonnet === null ? 0 : rateLimits.seven_day_sonnet?.used_percentage ?? undefined;
const weeklySonnetResetAt = epochSecondsToIsoString(rateLimits.seven_day_sonnet?.resets_at);
const weeklyOpusUsage = rateLimits.seven_day_opus === null ? 0 : rateLimits.seven_day_opus?.used_percentage ?? undefined;
const weeklyOpusResetAt = epochSecondsToIsoString(rateLimits.seven_day_opus?.resets_at);
```

- `epochSecondsToIsoString(s)`：`null`/`undefined`/非有限数返回 `undefined`；否则 `new Date(s * 1000).toISOString()`，即 `YYYY-MM-DDTHH:MM:SS.sssZ`（毫秒截断由 `Date` 完成：`s*1000` 取整方式同 JS `TimeClip`，向零截断）。
- 若 `|s*1000| > 8.64e15`，`toISOString()` 抛 `RangeError: Invalid time value`，异常一直传到 `main` 的 `catch`：stdout 无输出，stderr 打印 `Error parsing JSON: RangeError: Invalid time value ...`，退出码 1（用例 errors-12）。
- 全部 8 个字段都是 `undefined` 时结果为 `null`（`rate_limits` 缺失或为 `null` 也是 `null`）。
- rate_limits 不提供任何 extra usage 字段。

### 3.2 widget 需求与取数决策（`src/utils/usage-prefetch.ts`）

只要任意一行含下列类型之一就进入预取：`session-usage`、`weekly-usage`、`weekly-sonnet-usage`、`weekly-opus-usage`、`block-timer`、`reset-timer`、`weekly-reset-timer`、`extra-usage-utilization`、`extra-usage-remaining`、`extra-usage-used`。否则 `usageData = null`。

每个 widget 的字段需求：

| type | 需求字段（`suppressFetchError`） |
| --- | --- |
| `session-usage` | `sessionUsage` |
| `weekly-usage` | `weeklyUsage` |
| `weekly-sonnet-usage` | `weeklySonnetUsage` |
| `weekly-opus-usage` | `weeklyOpusUsage` |
| `block-timer`、`reset-timer` | `sessionResetAt`（抑制） |
| `weekly-reset-timer` | `weeklyResetAt`（抑制） |
| `extra-usage-utilization` | `extraUsageEnabled`、`extraUsageUtilization` |
| `extra-usage-remaining` | `extraUsageEnabled`、`extraUsageLimit`、`extraUsageUsed` |
| `extra-usage-used` | `extraUsageEnabled`、`extraUsageUsed` |

当 `item.metadata.cursor === "true"` 时额外需求（不抑制）：`session-usage` → `sessionResetAt`；`weekly-usage` → `weeklyResetAt`；`weekly-sonnet-usage` → `weeklySonnetResetAt`，备选 `weeklyResetAt`；`weekly-opus-usage` → `weeklyOpusResetAt`，备选 `weeklyResetAt`。注意这里不看 display 模式，time 模式下开着 cursor 也会产生需求。

算法：

```js
const rateLimitsData = extractUsageDataFromRateLimits(data?.rate_limits);
const requirements = getUsageFieldRequirements(lines);   // 按行、按 item 顺序展开
// 需求满足：rateLimitsData?.[field] !== undefined，或任一备选字段 !== undefined
// missing：未满足需求的 field 去重（Set，保持首次出现顺序）
// suppressFetchError = missing.size > 0 && 所有未满足的需求都带 suppressFetchError
if (missingFields.length === 0) return rateLimitsData;
const apiData = await fetchUsageData({ requiredFields: missingFields });
if (apiData.error && missingRequirements.suppressFetchError) return rateLimitsData;
return mergeUsageData(rateLimitsData, apiData);
```

`mergeUsageData(rateLimitsData, apiData)`：先取 `apiData` 中所有 `!== undefined` 的 13 个数据字段，再用 `rateLimitsData` 中 `!== undefined` 的字段覆盖，最后若 `apiData.error` 为真加上 `error`。13 个数据字段：`sessionUsage`、`sessionResetAt`、`weeklyUsage`、`weeklyResetAt`、`weeklySonnetUsage`、`weeklySonnetResetAt`、`weeklyOpusUsage`、`weeklyOpusResetAt`、`extraUsageEnabled`、`extraUsageLimit`、`extraUsageUsed`、`extraUsageUtilization`、`extraUsageCurrency`。

结果可能是 `null`（例如只有计时器且取数出错被抑制，而 stdin 无 rate_limits）；widget 中统一用 `context.usageData ?? {}`。

要点：同一请求中只要有一个不抑制的缺失需求，错误就会写进 `usageData.error`，所有缺数据的 widget（包括计时器）都显示错误文本（用例 errors-01 与 errors-02 的对比）。

## 4. 取数（`src/utils/usage-fetch.ts`）

### 4.1 常量

| 名称 | 值 |
| --- | --- |
| `CACHE_DIR` | `path.join(os.homedir(), ".cache", "ccstatusline")`（`os.homedir()` 优先 `$HOME`） |
| `CACHE_FILE` | `CACHE_DIR/usage.json` |
| `LOCK_FILE` | `CACHE_DIR/usage.lock` |
| `CACHE_MAX_AGE` | 180 秒 |
| `LOCK_MAX_AGE` | 30 秒 |
| `DEFAULT_RATE_LIMIT_BACKOFF` | 300 秒 |
| `USAGE_API_HOST` / `USAGE_API_PATH` | `api.anthropic.com` / `/api/oauth/usage` |
| `USAGE_API_TIMEOUT_MS` | 5000 |
| `MACOS_USAGE_CREDENTIALS_SERVICE` | `Claude Code-credentials` |
| `FIVE_HOUR_BLOCK_MS` / `SEVEN_DAY_WINDOW_MS` | `18000000` / `604800000` |

`now` 一律是 `Math.floor(Date.now() / 1000)`（秒）。

### 4.2 流程

模块级内存缓存 `cachedUsageData` 只在同一进程内第二次调用时生效；状态栏每次渲染只调用一次 `fetchUsageData`，Rust 实现可以不做内存缓存。

```js
const token = getUsageToken();                                  // 每次都先读凭据
const currentTokenHash = token ? sha256(token).hex.slice(0, 16) : null;
// 1. 新鲜缓存
try {
  const fileAge = now - Math.floor(fs.statSync(CACHE_FILE).mtimeMs / 1000);
  if (fileAge < 180) {
    const raw = fs.readFileSync(CACHE_FILE, "utf8");
    const fileData = parseCachedUsageData(raw);
    if (fileData && !fileData.error && tokenHashMatches(readCachedTokenHash(raw), currentTokenHash)
        && hasRequiredUsageFields(fileData, requiredFields)) return fileData;
  }
} catch {}
// 2. 无凭据
if (!token) return getStaleUsageOrError("no-credentials", ...);
// 3. 锁
const activeLock = readActiveUsageLock(now);
if (activeLock) return getStaleUsageOrError(activeLock.error, ...);
// 4. 请求
writeUsageLock(now + 30, "timeout");
const response = await fetchFromUsageApi(token);
if (response.kind === "rate-limited") {
  writeUsageLock(now + response.retryAfterSeconds, "rate-limited");
  return getStaleUsageOrError("rate-limited", ...);
}
if (response.kind === "error") return getStaleUsageOrError("api-error", ...);   // 锁保持 now+30 timeout
const usageData = parseUsageApiResponse(response.body);
if (!usageData || (usageData.sessionUsage === undefined && usageData.weeklyUsage === undefined)) {
  writeUsageLock(now + 30, "parse-error");
  return getStaleUsageOrError("parse-error", ...);
}
try { mkdir -p CACHE_DIR; fs.writeFileSync(CACHE_FILE, JSON.stringify({ ...usageData, tokenHash: currentTokenHash ?? undefined })); } catch {}
if (hasRequiredUsageFields(usageData, requiredFields)) fs.rmSync(LOCK_FILE, { force: true });
return usageData;
// 外层 catch（理论上不可达）：写 parse-error 锁并 getStaleUsageOrError("parse-error")
```

`tokenHashMatches(cached, current)`：`current === null` 时恒为真；否则 `cached === current`（缓存没有 `tokenHash` 时为 `undefined`，不匹配）。

`hasRequiredUsageField(data, field)` 为真的条件（任一）：

1. `data[field] !== undefined`；
2. `field` 是 `sessionResetAt`/`weeklyResetAt`/`weeklySonnetResetAt`/`weeklyOpusResetAt`，且对应的 `sessionUsage`/`weeklyUsage`/`weeklySonnetUsage`/`weeklyOpusUsage` `!== undefined`（API 在窗口无用量时 `resets_at` 可能为 null）；
3. `data.extraUsageEnabled !== undefined` 且 `field` ∈ {`extraUsageLimit`, `extraUsageUsed`, `extraUsageUtilization`}。

`getStaleUsageOrError(error, ...)`：不看文件年龄读取 `usage.json`；token 哈希必须匹配（规则同上）；解析成功、无 `error`、且 `hasRequiredUsageFields` 为真时返回该数据（不带 error）；否则返回 `{ error }`。

`error` 取值与显示（`getUsageErrorMessage`）：

| error | 文本 |
| --- | --- |
| `no-credentials` | `[无凭证]` |
| `timeout` | `[超时]` |
| `rate-limited` | `[频率限制]` |
| `api-error` | `[API 错误]` |
| `parse-error` | `[解析错误]` |

错误文本不加标签，也不受 rawValue 影响。最终输出时空格会被通用渲染器换成 U+00A0（`[API 错误]`）。

### 4.3 凭据（只描述位置与字段）

- 非 macOS：`getClaudeConfigDir()/.credentials.json`，读取 `claudeAiOauth.accessToken`。
  - `getClaudeConfigDir()`：若 `$CLAUDE_CONFIG_DIR` 非空，取 `path.resolve` 后的路径；该路径存在且是目录，或根本不存在，则使用它；存在但不是目录则回退。回退值 `~/.claude`。
  - Schema：`{ claudeAiOauth?: { accessToken?: string | null } }`（非严格对象，多余字段忽略）。文件不存在、不是 JSON、schema 不符、`accessToken` 为 `null`/缺失 → 无 token。`accessToken === ""` 也视为无 token（`if (!token)`）。
- macOS（`process.platform === "darwin"`），依次尝试，取第一个非空 token：
  1. `security find-generic-password -s "Claude Code-credentials" -w`，stdout `trim()` 后按上述 schema 解析。
  2. `security dump-keychain`（`maxBuffer` 8 MiB），按 `/(?=^keychain:\s)/m` 切块；每块用 `/"svce"<blob>="([^"]+)"/` 取 service，保留以 `Claude Code-credentials` 开头且不等于它本身的 service；修改时间取 `"mdat"<timedate>=` 的引号值或 `0x` 十六进制解码值，清理 `\000`/NUL 后必须匹配 `^\d{14}Z$`；同名 service 去重，按修改时间降序（有时间的排前，再按出现顺序）逐个执行 `security find-generic-password -s <service> -w`。
  3. 回退到 `.credentials.json`。
  - 所有 `security` 调用：`stdio: ["pipe","pipe","ignore"]`，失败返回 `null`，无超时。

### 4.4 HTTP 请求

通过 MITM 代理实测，Node 发出的请求逐字节为：

```text
GET /api/oauth/usage HTTP/1.1\r\n
Authorization: Bearer <token>\r\n
anthropic-beta: oauth-2025-04-20\r\n
Host: api.anthropic.com\r\n
Connection: close\r\n
\r\n
```

没有 `User-Agent`、`Accept`。经代理时先发：

```text
CONNECT api.anthropic.com:443 HTTP/1.1\r\n
Host: api.anthropic.com:443\r\n
Proxy-Connection: close\r\n
\r\n
```

代理 URL 含用户名或密码时追加 `Proxy-Authorization: Basic base64(decodeURIComponent(user):decodeURIComponent(pass))`。代理 URL 协议为 `https:` 时先与代理建立 TLS。

代理选择（`getUsageApiProxyUrl`）：只看 `process.env.HTTPS_PROXY`（大写），`trim()` 后为空视为未设置；不看 `https_proxy`、`HTTP_PROXY`、`ALL_PROXY`、`NO_PROXY`。`new URL(proxyUrl)` 抛错时（如 `::not a url::`）请求选项构造失败，直接按 `error` 处理（`api-error`，用例 errors-10）。未设置代理时用 Node 默认 https agent 直连。

超时：`https.request` 的 `timeout: 5000` 是 socket 空闲超时（5 秒内无读写即触发），触发后 `destroy()` 并按 `error` 处理。没有总时长上限，响应体也没有大小上限。

响应分类（`fetchFromUsageApi`）：

| 条件 | 结果 |
| --- | --- |
| `statusCode === 200` 且响应体非空 | `success`，body 为 UTF-8 文本 |
| `statusCode === 429` | `rate-limited`，`retryAfterSeconds = parseRetryAfterSeconds(headers["retry-after"]) ?? 300` |
| 其他状态码、200 空响应体、连接错误、超时、TLS 错误 | `error` |

`parseRetryAfterSeconds(value, nowMs)`：数组取第一个；`trim()` 后为空返回 `null`；全数字（`/^\d+$/`）时 `parseInt`，`> 0` 才返回；否则 `Date.parse` 解析 HTTP 日期，`Math.ceil((t - nowMs) / 1000)`，`> 0` 才返回；其余 `null`。

已知差异点：`https-proxy-agent` 在代理对 CONNECT 返回非 200 时，会把代理的响应当作目标服务器的响应回放，因此代理返回 `429 + Retry-After` 也会被当作用量 API 的频率限制。这只在代理异常时出现。

### 4.5 API 响应解析

Schema（均为宽松对象，多余字段忽略）：

```js
UsageApiBucketSchema = z.looseObject({
  utilization: z.number().nullable().optional(),
  resets_at: z.string().nullable().optional()
}).nullable().optional();
UsageApiResponseSchema = z.looseObject({
  five_hour, seven_day, seven_day_sonnet, seven_day_opus: UsageApiBucketSchema,
  extra_usage: z.looseObject({
    is_enabled: z.boolean().nullable().optional(),
    monthly_limit: z.number().nullable().optional(),
    used_credits: z.number().nullable().optional(),
    utilization: z.number().nullable().optional(),
    currency: z.string().nullable().optional()
  }).nullable().optional()
});
```

JSON 解析失败或 schema 不符（例如 `utilization` 是字符串、顶层是数组）→ `parse-error`。

映射：

| 结果字段 | 来源 |
| --- | --- |
| `sessionUsage` | `five_hour`：bucket 为 `null` → `0`；bucket 缺失 → `undefined`；否则 `utilization ?? undefined` |
| `sessionResetAt` | `five_hour?.resets_at ?? undefined` |
| `weeklyUsage` / `weeklyResetAt` | `seven_day`，规则同上 |
| `weeklySonnetUsage` / `weeklySonnetResetAt` | `seven_day_sonnet`，规则同上 |
| `weeklyOpusUsage` / `weeklyOpusResetAt` | `seven_day_opus`，规则同上 |
| `extraUsageEnabled` | `extra_usage?.is_enabled ?? undefined` |
| `extraUsageLimit` | `extra_usage?.monthly_limit ?? undefined`（单位：分） |
| `extraUsageUsed` | `extra_usage?.used_credits ?? undefined`（单位：分） |
| `extraUsageUtilization` | `extra_usage?.utilization ?? undefined` |
| `extraUsageCurrency` | `extra_usage?.currency ?? undefined` |

### 4.6 缓存文件 `usage.json`

- 内容：`JSON.stringify({ ...usageData, tokenHash })`，键顺序固定为第 3.2 节的 13 个字段顺序再加 `tokenHash`，值为 `undefined` 的键省略（`tokenHash` 在无 token 时省略，但写缓存只发生在有 token 时）。数字按 JS 规则序列化（`37.0` 写作 `37`，指数形式如 `1e+21`）。示例（实测）：

```json
{"sessionUsage":37,"sessionResetAt":"2026-12-14T15:00:00.512345+00:00","weeklyUsage":12.5,"weeklyResetAt":"2026-12-18T03:00:00+00:00","weeklySonnetUsage":4,"weeklyOpusUsage":0,"extraUsageEnabled":true,"extraUsageLimit":5000,"extraUsageUsed":1234,"extraUsageUtilization":24.68,"extraUsageCurrency":"EUR","tokenHash":"f107256e2eaaa3db"}
```

- `tokenHash` = `sha256(token)` 十六进制前 16 位。
- 读取 schema：13 个字段都允许 `null`（读作 `undefined`），类型为 number/string/boolean；另有 `error: string | null`，只有属于 5 种错误枚举时才保留。任一字段类型不符 → 整个文件视为无效。
- 新鲜度：`now - floor(mtimeMs/1000) < 180`，按文件 mtime 而不是内容。
- 写入：`mkdir -p` 后直接 `writeFileSync`（非原子、无文件锁），失败静默忽略。即使不满足 `requiredFields` 也会写。

### 4.7 锁文件 `usage.lock`

- 内容：`{"blockedUntil":<秒>,"error":"timeout"|"rate-limited"|"parse-error"}`。
- 读取（`readActiveUsageLock`）：
  - 能解析为 `{ blockedUntil: number, error?: 上述三者之一 }`：`blockedUntil > now` 时有效，error 缺失视为 `timeout`；否则无效（不再看 mtime）。
  - 无法解析或 schema 不符（非 JSON、`error` 为 `api-error` 或 `null` 等）：用 `floor(mtimeMs/1000) + 30 > now` 判断，有效时 error 为 `timeout`。
- 写入时机：发请求前写 `now+30 / timeout`（防止并发进程同时请求）；429 改写为 `now+retryAfter / rate-limited`；解析失败改写为 `now+30 / parse-error`；成功且满足需求时删除；其他失败保持请求前写的锁。写入失败静默。

## 5. 通用渲染规则

### 5.1 metadata 键

所有布尔开关的判断都是 `item.metadata?.[key] === "true"`（字符串）。

| 键 | 取值 | 适用 widget |
| --- | --- | --- |
| `display` | `progress`、`progress-short`、`slider`、`slider-only`，其他值或缺失为 `time` | 全部百分比类、`extra-usage-utilization`、两个计时器 |
| `invert` | `"true"` | 同上 |
| `cursor` | `"true"` | 四个百分比类（session/weekly/sonnet/opus） |
| `compact` | `"true"` | 两个计时器 |
| `absolute` | `"true"` | 两个计时器 |
| `hour12` | `"true"` | 两个计时器（仅 absolute） |
| `weekday` | `"true"` | `weekly-reset-timer`（仅 absolute） |
| `hours` | `"true"` | `weekly-reset-timer`（非 absolute 时只显示小时） |
| `timezone` | 非空字符串 | 两个计时器（仅 absolute） |
| `locale` | 非空字符串 | 两个计时器（仅 absolute），渲染时原样使用，不做规范化 |
| `hideIfDisabled` | `"true"` | 三个 extra-usage widget |

### 5.2 标签与 rawValue

```js
function formatRawOrLabeledValue(item, labelPrefix, value) {
  return item.rawValue ? value : `${labelPrefix}${value}`;
}
```

`settings.minimalistMode === true` 时通用渲染器把每个 widget 当作 `rawValue: true` 渲染（因此计时器的加载文本也变成 `[Loading]`，用例 percent-08）。

### 5.3 百分比文本

`x.toFixed(1)` + `%`。JS `toFixed` 取与真实二进制值最接近的一位小数，**恰好在中点时取较大者**；Rust 的 `format!("{:.1}")` 中点时取偶数，二者不同：

| x | JS `toFixed(1)` | Rust `{:.1}` |
| --- | --- | --- |
| 0.25 | `0.3` | `0.2` |
| 12.25 | `12.3` | `12.2` |
| 41.25 | `41.3` | `41.2` |
| 23.45（二进制略小于） | `23.4` | `23.4` |
| 99.95（二进制略大于） | `100.0` | `100.0` |

实现建议：用精确十进制展开（或 `{:.20}` 之类足够长的精确输出）判断第二位之后是否恰为 `5000…`，是则向上进位；本文所有百分比在调用前都已非负。

### 5.4 三种条形图

用量进度条（`makeTimerProgressBar2`，用于百分比类与超额占比，宽度 progress=32、progress-short=16）：

```js
const clampedPercent = Math.max(0, Math.min(100, percent));
const filledWidth = Math.round(clampedPercent / 100 * width);
const cursorPos = options?.cursorPercent !== undefined
  ? Math.min(Math.floor(Math.max(0, Math.min(100, options.cursorPercent)) / 100 * width), width - 1) : -1;
for (i = 0; i < width; i++) bar += i === cursorPos ? "│" : i < filledWidth ? "█" : "░";
```

显示为 `[` + bar + `] ` + 百分比。

滑块（`makeSliderBar`，宽度固定 10）：同样的 `Math.round` 填充和 cursor 规则，字符为 `│`（U+2502）、`▓`（U+2593）、`░`（U+2591）。不加方括号。

计时器进度条（`makeTimerProgressBar3/4`，宽度同上）：`filled = Math.floor(clamped / 100 * width)`，`█` 重复 filled 次加 `░` 补齐，没有 cursor。

`Math.round` 对非负数是四舍五入（.5 向上），与 Rust `f64::round` 对非负数一致。

## 6. 窗口与时间（`src/utils/usage-windows.ts`）

### 6.1 窗口

```js
function buildUsageWindow(resetAtMs, nowMs, durationMs) {
  if (!isFinite(resetAtMs) || !isFinite(nowMs) || !isFinite(durationMs) || durationMs <= 0) return null;
  const startAtMs = resetAtMs - durationMs;
  const elapsedMs = clamp(nowMs - startAtMs, 0, durationMs);
  const remainingMs = durationMs - elapsedMs;
  const elapsedPercent = elapsedMs / durationMs * 100;
  return { elapsedMs, remainingMs, elapsedPercent, remainingPercent: 100 - elapsedPercent };
}
```

- 5 小时窗口（`resolveUsageWindowWithFallback`）：`sessionResetAt` 为真值且 `Date.parse` 成功 → 以它为重置时刻；否则回退 `getCachedBlockMetrics()`（`src/utils/jsonl-cache.ts`），有结果时窗口为 `[startTime, startTime+5h]`；都没有返回 `null`。
  - `getCachedBlockMetrics` 先读 `~/.cache/ccstatusline/block-cache-<sha256(path.resolve(claudeConfigDir)) 前 16 位>.json`（`{"startTime": ISO, "configDir": 绝对路径}`，`configDir` 必须与当前配置目录一致，`now <= startTime+5h` 才有效），否则扫描 transcript 计算块（`getBlockMetrics`，见负责 jsonl 的规格）并写回该缓存。只有在 `sessionResetAt` 不可用时才会触发，属于惰性调用。
- 周窗口：`weekly-usage` 与 `weekly-reset-timer` 用 `weeklyResetAt`；`weekly-sonnet-usage` 用 `weeklySonnetResetAt ?? weeklyResetAt`；`weekly-opus-usage` 用 `weeklyOpusResetAt ?? weeklyResetAt`；时长 7 天；无回退。
- `nowMs` 为每次调用时的 `Date.now()`。

`Date.parse` 需要支持的输入（V8 实测）：

| 输入 | 结果 |
| --- | --- |
| `2026-12-14T15:00:00.512345+00:00` | 毫秒截断为 `.512` |
| `2026-12-14T15:00:00Z`、`2026-12-14T15:00Z` | UTC |
| `2026-12-14T15:00:00+0800` | 偏移可无冒号 |
| `2026-12-14 15:00:00Z` | 空格分隔也接受 |
| `2026-12-14` | 按 UTC 零点 |
| `2026-12-14T15:00:00`（无偏移） | 按本地时区 |
| `Mon, 14 Dec 2026 15:00:00 GMT` | RFC 1123 |
| `garbage`、空串 | NaN → 窗口为 null（空串在前面的真值判断就返回 null） |

stdin 和 API 实际只会产生带 `Z` 或 `+00:00` 的 ISO 字符串；其他形式只在手写缓存时出现。

### 6.2 剩余时长

```js
function formatUsageDuration(durationMs, compact = false, useDays = true) {
  const clampedMs = Math.max(0, durationMs);
  const totalHours = Math.floor(clampedMs / 3600000);
  const m = Math.floor(clampedMs % 3600000 / 60000);
  const d = useDays ? Math.floor(totalHours / 24) : 0;
  const h = useDays ? totalHours % 24 : totalHours;
  const parts = [d > 0 && `${d}天`, h > 0 && `${h}时`, m > 0 && `${m}分`].filter(Boolean);
  return parts.length > 0 ? parts.join(compact ? "" : " ") : "0分";
}
```

例：`5时`、`2时 30分` / `2时30分`、`3天 4时 5分` / `3天4时5分`、`7天`、`168时`（useDays=false）、`76时 5分`、`0分`。秒被截断。

### 6.3 重置时刻（`formatUsageResetAt`）

调用形式：`formatUsageResetAt(resetAt, compact, timezone, locale, hour12, weekday)`；`reset-timer` 的 `weekday` 恒为 `false`。

1. `resetAt` 为假值或 `Date.parse` 为 NaN → 返回 `null`。
2. `timezone` 未设置或恰为字符串 `"UTC"` → `formatResetAtUtc`。
3. 否则 `resolvedTimezone = timezone === "local" ? undefined : timezone`，`resolvedLocale = locale || "en-US"`，调用 `formatResetAtInTimezone`；结果为 `null` 且 `resolvedLocale !== "en-US"` 时用 `en-US` 再试一次；仍为 `null` 则 `formatResetAtUtc`。

`formatResetAtUtc`（全部用 UTC 字段，月/日/时/分两位补零，`hour12` 时小时不补零）：

| compact | hour12 | weekday | 格式 | 例 |
| --- | --- | --- | --- | --- |
| 否 | 否 | 否 | `YYYY-MM-DD HH:mm UTC` | `2026-03-12 20:25 UTC` |
| 是 | 否 | 否 | `MM-DD HH:mmZ` | `03-12 20:25Z` |
| 否 | 是 | 否 | `YYYY-MM-DD h:mm AM UTC` | `2026-03-12 8:25 PM UTC` |
| 是 | 是 | 否 | `MM-DD h:mm AMZ` | `03-12 8:25 PMZ` |
| 否 | 否 | 是 | `Www HH:mm UTC` | `Fri 01:25 UTC` |
| 是 | 否 | 是 | `Www HH:mmZ` | `Fri 01:25Z` |
| 否 | 是 | 是 | `Www h:mm AM UTC` | `Fri 1:25 AM UTC` |
| 是 | 是 | 是 | `Www h:mm AMZ` | `Fri 1:25 AMZ` |

`h = hour % 12 || 12`，`AM` 当 `hour < 12`，否则 `PM`；`Www` ∈ `Sun Mon Tue Wed Thu Fri Sat`。年份为 `getUTCFullYear()` 原样（不补零）。

`formatResetAtInTimezone(date, compact, timeZone, locale, hour12, weekday)`：

```js
const options = { timeZone, hour: "2-digit", minute: "2-digit", hour12, timeZoneName: "short" };
if (weekday) options.weekday = "short";
else { options.year = "numeric"; options.month = "2-digit"; options.day = "2-digit"; }
const parts = new Intl.DateTimeFormat(locale, options).formatToParts(date);
const get = (type) => parts.find((p) => p.type === type)?.value ?? "";
// hour12 时：displayHour = hour.startsWith("0") ? hour.slice(1) : hour   （只去一个 ASCII "0"）
//           dayPeriod 规范化：dayPeriod.replace(/\./g, "").toUpperCase()
//           time = `${displayHour}:${minute}` + (规范化后非空 ? ` ${规范化}` : "")
// 非 hour12：time = `${hour}:${minute}`
// weekday：缺 weekday/hour/minute → null；compact ? `${weekday} ${time}` : `${weekday} ${time} ${tzName}`
// 日期：缺 year/month/day/hour/minute → null；compact ? `${month}-${day} ${time}` : `${year}-${month}-${day} ${time} ${tzName}`
// 构造或格式化抛异常（非法时区、非法 locale 标签）→ null
```

注意：

- 组装时用固定的 ASCII `-`、`:`、空格，与 locale 的日期顺序无关；但各部分的值（数字体系、星期名、上下午、时区名）来自 locale。
- `hour12: false` 在所有常见 locale 下给出 `00`–`23`；`hour12: true` 在 `ja-JP` 下是 h11（正午、午夜为 `00`，去零后显示 `0`），其他常见 locale 为 h12（`12`）。
- `timezone` 不区分大小写，接受别名（`US/Eastern`）、`Etc/GMT-8`、偏移形式（`+08:00`、`-0530`、`+08`）；`utc`、`Etc/UTC`、`GMT`、`Etc/GMT` 因不等于字符串 `"UTC"` 会走 Intl 路径，时区名为 `UTC`。无效时区（如 `Mars/Phobos`、`Z`）抛 RangeError → 回退 UTC 格式。
- `timezone === "local"` 使用进程时区（`TZ` 环境变量，未设置时 `/etc/localtime`）。
- `locale` 语法非法（如 `not a locale!`）→ 抛异常 → en-US 重试。语法合法但不受支持（如 `xx`）不会抛异常，ICU 回退到进程默认 locale（由 `LANG`/`LC_ALL` 决定，未设置时为 `und`，结果与英文相同）。
- 规范化只删除 `.`，保留其他字符：`es-ES` 的 `a. m.` 变为 `A M`（U+202F 窄不换行空格保留）；`en-CA` 的 `p.m.` → `PM`；`sv-SE` 的 `fm` → `FM`；CJK 不变。
- 默认 locale 是 `en-US`，与系统 locale 无关。

en-US 的 `timeZoneName: "short"`：下表所列时区用缩写（标准/夏令），其余全部为 `GMT±H` 或 `GMT±H:MM`（偏移为 0 时为 `GMT`，如 `Europe/London` 冬季 `GMT`、夏季 `GMT+1`；`Asia/Kolkata` 为 `GMT+5:30`），`UTC` 类时区为 `UTC`。表中名称为 ICU 规范名，别名按规范名处理。

| 标准/夏令 | 时区 |
| --- | --- |
| HAST/HADT | America/Adak |
| AKST/AKDT | America/Anchorage, America/Juneau, America/Metlakatla, America/Nome, America/Sitka, America/Yakutat |
| AST/AST | America/Anguilla, America/Antigua, America/Aruba, America/Barbados, America/Blanc-Sablon, America/Curacao, America/Dominica, America/Grenada, America/Guadeloupe, America/Kralendijk, America/Lower_Princes, America/Marigot, America/Martinique, America/Montserrat, America/Port_of_Spain, America/Puerto_Rico, America/Santo_Domingo, America/St_Barthelemy, America/St_Kitts, America/St_Lucia, America/St_Thomas, America/St_Vincent, America/Tortola |
| CST/CST | America/Bahia_Banderas, America/Belize, America/Chihuahua, America/Costa_Rica, America/El_Salvador, America/Guatemala, America/Managua, America/Merida, America/Mexico_City, America/Monterrey, America/Regina, America/Swift_Current, America/Tegucigalpa |
| MST/MDT | America/Boise, America/Cambridge_Bay, America/Ciudad_Juarez, America/Denver, America/Edmonton, America/Inuvik |
| EST/EST | America/Cancun, America/Cayman, America/Coral_Harbour, America/Jamaica, America/Panama |
| CST/CDT | America/Chicago, America/Indiana/Knox, America/Indiana/Tell_City, America/Matamoros, America/Menominee, America/North_Dakota/Beulah, America/North_Dakota/Center, America/North_Dakota/New_Salem, America/Ojinaga, America/Rankin_Inlet, America/Resolute, America/Winnipeg |
| MST/MST | America/Creston, America/Dawson_Creek, America/Fort_Nelson, America/Phoenix |
| EST/EDT | America/Detroit, America/Grand_Turk, America/Indiana/Marengo, America/Indiana/Petersburg, America/Indiana/Vevay, America/Indiana/Vincennes, America/Indiana/Winamac, America/Indianapolis, America/Iqaluit, America/Kentucky/Monticello, America/Louisville, America/Nassau, America/New_York, America/Port-au-Prince, America/Toronto |
| AST/ADT | America/Glace_Bay, America/Goose_Bay, America/Halifax, America/Moncton, America/Thule, Atlantic/Bermuda |
| PST/PDT | America/Los_Angeles, America/Tijuana, America/Vancouver |
| HST/HST | Pacific/Honolulu |

该表由 `Intl.supportedValuesOf("timeZone")` 在 2026-01-15 与 2026-07-15 两个时刻生成，重新生成脚本：

```js
const f = (z, iso) => new Intl.DateTimeFormat("en-US", { timeZone: z, timeZoneName: "short" })
  .formatToParts(new Date(iso)).find((p) => p.type === "timeZoneName").value;
for (const z of Intl.supportedValuesOf("timeZone")) {
  const a = f(z, "2026-01-15T12:00:00Z"), b = f(z, "2026-07-15T12:00:00Z");
  if (!(a.startsWith("GMT") && b.startsWith("GMT"))) console.log(a + "/" + b, z);
}
```

常用 locale 的各部分取值（2026-03 前后实测，` ` 为 U+202F，`−` 为减号 U+2212）：

| locale | AM 原值 | PM 原值 | 正午 hour12 的 hour | 周一..周日 weekday short | Asia/Shanghai | America/New_York 冬/夏 | Europe/Paris 冬/夏 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| en-US | `AM` | `PM` | `12` | Mon Tue Wed Thu Fri Sat Sun | `GMT+8` | `EST` / `EDT` | `GMT+1` / `GMT+2` |
| en-CA | `a.m.` | `p.m.` | `12` | Mon Tue Wed Thu Fri Sat Sun | `GMT+8` | `EST` / `EDT` | `GMT+1` / `GMT+2` |
| en-GB | `am` | `pm` | `12` | Mon Tue Wed Thu Fri Sat Sun | `GMT+8` | `GMT-5` / `GMT-4` | `CET` / `CEST` |
| fr-FR | `AM` | `PM` | `12` | lun. mar. mer. jeu. ven. sam. dim. | `UTC+8` | `UTC−5` / `UTC−4` | `UTC+1` / `UTC+2` |
| fr-CA | `a.m.` | `p.m.` | `12` | lun. mar. mer. jeu. ven. sam. dim. | `UTC+8` | `HNE` / `HAE` | `UTC+1` / `UTC+2` |
| de-DE | `AM` | `PM` | `12` | Mo Di Mi Do Fr Sa So | `GMT+8` | `GMT-5` / `GMT-4` | `MEZ` / `MESZ` |
| es-ES | `a. m.` | `p. m.` | `12` | lun mar mié jue vie sáb dom | `GMT+8` | `GMT-5` / `GMT-4` | `CET` / `CEST` |
| es-MX | `a.m.` | `p.m.` | `12` | lun mar mié jue vie sáb dom | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| ja-JP | `午前` | `午後` | `00` | 月 火 水 木 金 土 日 | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| ko-KR | `오전` | `오후` | `12` | 월 화 수 목 금 토 일 | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| zh-CN | `上午` | `下午` | `12` | 周一 周二 周三 周四 周五 周六 周日 | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| zh-TW | `上午` | `下午` | `12` | 週一 週二 週三 週四 週五 週六 週日 | `GMT+8` | `EST` / `EDT` | `GMT+1` / `GMT+2` |
| pt-BR | `AM` | `PM` | `12` | seg. ter. qua. qui. sex. sáb. dom. | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| it-IT | `AM` | `PM` | `12` | lun mar mer gio ven sab dom | `GMT+8` | `GMT-5` / `GMT-4` | `CET` / `CEST` |
| nl-NL | `a.m.` | `p.m.` | `12` | ma di wo do vr za zo | `GMT+8` | `EST` / `EDT` | `CET` / `CEST` |
| sv-SE | `fm` | `em` | `12` | mån tis ons tors fre lör sön | `GMT+8` | `GMT−5` / `GMT−4` | `CET` / `CEST` |
| pl-PL | `AM` | `PM` | `12` | pon. wt. śr. czw. pt. sob. niedz. | `GMT+8` | `GMT-5` / `GMT-4` | `CET` / `CEST` |
| ru-RU | `AM` | `PM` | `12` | пн вт ср чт пт сб вс | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| hi-IN | `am` | `pm` | `12` | सोम मंगल बुध गुरु शुक्र शनि रवि | `GMT+8` | `GMT-5` / `GMT-4` | `GMT+1` / `GMT+2` |
| ar-SA | `ص` | `م` | `١٢` | الاثنين الثلاثاء الأربعاء الخميس الجمعة السبت الأحد | `غرينتش+٨` | `غرينتش-٥` / `غرينتش-٤` | `غرينتش+١` / `غرينتش+٢` |

`ar-SA` 的年、月、日、时、分都是阿拉伯-印度数字（`٢٠٢٦-٠٣-١٢ ١١:٢٥ م غرينتش+٣`），hour 以 `٠` 开头时不会去零（只比较 ASCII `0`）。上表之外的 locale 需要 CLDR 数据才能逐字节一致，见第 10 节。

## 7. 各 widget 渲染

下列伪代码中 `data = context.usageData ?? {}`，`label` 为第 1 节的标签，`fmt(v) = formatRawOrLabeledValue(item, label, v)`，`pct(x) = x.toFixed(1) + "%"`。

### 7.1 百分比类（session / weekly / weekly-sonnet / weekly-opus）

四者结构相同，只是字段、标签和 cursor 窗口不同：

| type | 字段 | cursor 窗口 |
| --- | --- | --- |
| `session-usage` | `sessionUsage` | 5 小时窗口（含 block 回退） |
| `weekly-usage` | `weeklyUsage` | `weeklyResetAt` |
| `weekly-sonnet-usage` | `weeklySonnetUsage` | `weeklySonnetResetAt ?? weeklyResetAt` |
| `weekly-opus-usage` | `weeklyOpusUsage` | `weeklyOpusResetAt ?? weeklyResetAt` |

```js
if (data[field] === undefined) return data.error ? getUsageErrorMessage(data.error) : null;
const percent = Math.max(0, Math.min(100, data[field]));
const rendered = invert ? 100 - percent : percent;
const cursor = cursorFlag ? (window ? { cursorPercent: window.elapsedPercent } : undefined) : undefined;
switch (display) {
  case "progress": case "progress-short":
    return fmt(`[${makeTimerProgressBar2(rendered, display === "progress" ? 32 : 16, cursor)}] ${pct(rendered)}`);
  case "slider":      return fmt(`${makeSliderBar(rendered, 10, cursor)} ${pct(rendered)}`);
  case "slider-only": return fmt(makeSliderBar(rendered, 10, cursor));
  default:            return fmt(pct(rendered));      // time 模式：cursor 不显示，invert 仍生效
}
```

cursor 位置表示时间窗口已过去的比例；窗口无法计算时不画 cursor。

### 7.2 `extra-usage-utilization`

```js
if (data.extraUsageEnabled === false) return hideIfDisabled ? null : fmt("n/a");
if (data.extraUsageEnabled !== true || data.extraUsageUtilization === undefined)
  return data.error ? getUsageErrorMessage(data.error) : null;
// 之后与 7.1 相同，但永远没有 cursor
```

### 7.3 `extra-usage-remaining` 与 `extra-usage-used`

```js
if (data.extraUsageEnabled === false) return hideIfDisabled ? null : fmt("n/a");
// remaining:
if (data.extraUsageEnabled !== true || data.extraUsageLimit === undefined || data.extraUsageUsed === undefined)
  return data.error ? getUsageErrorMessage(data.error) : null;
const remaining = Math.max(0, data.extraUsageLimit / 100 - data.extraUsageUsed / 100);   // 先各自除 100 再相减
return fmt(formatUsageCurrency(remaining, data.extraUsageCurrency));
// used:
if (data.extraUsageEnabled !== true || data.extraUsageUsed === undefined) return 错误或 null;
return fmt(formatUsageCurrency(data.extraUsageUsed / 100, data.extraUsageCurrency));
```

这两个 widget 不读 `display`/`invert`。

`formatUsageCurrency(amount, currency)`：

```js
amount.toLocaleString("en-US", { style: "currency", currency: currency ?? "USD",
  minimumFractionDigits: 2, maximumFractionDigits: 2 });
// 抛异常（currency 不是 3 个 ASCII 字母）时改用 "USD" 重试
```

精确规则：

- 取整：先得到 f64 的最短往返十进制表示（与 Rust `{}`/ryu 相同的数字串），再在第 2 位小数按 half-expand（中点远离零）取整。所以 `1.005 → 1.01`、`0.005 → 0.01`、`1.045 → 1.05`、`37.655 → 37.66`，与 `toFixed(2)` 不同（`1.005.toFixed(2) === "1.00"`）。
- 整数部分每 3 位加 `,`（`1,234,567.89`）。
- 负数：`-` 放在最前（`-$1.50`、`-XYZ 1.50`），`-0.001` 显示 `-$0.00`；remaining 不会为负，used 只在 API 给负值时出现。
- 货币代码大小写不敏感（`usd`、`jpy` 合法）；必须是 3 个 ASCII 字母，否则（`dollars`、`US`、空串、带空格）回退 USD。
- 符号表（en-US，ICU 78.3）——前缀直接连数字：

| 代码 | 前缀 | 代码 | 前缀 |
| --- | --- | --- | --- |
| USD | `$` | AUD | `A$` |
| EUR | `€` | BRL | `R$` |
| GBP | `£` | CAD | `CA$` |
| JPY | `¥` | CNY | `CN¥` |
| INR | `₹` | HKD | `HK$` |
| KRW | `₩` | MXN | `MX$` |
| ILS | `₪` | NZD | `NZ$` |
| PHP | `₱` | TWD | `NT$` |
| VND | `₫` | XCD | `EC$` |

  以下前缀后接 U+00A0：`XAF` → `FCFA `、`XOF` → `F CFA `、`XPF` → `CFPF `、`XCG` → `Cg. `。其他任何合法的三字母代码（包括 ISO 中不存在的 `XYZ`）→ 大写代码 + U+00A0（`XYZ 1,234.50`）。
- 小数位固定 2 位，不受货币默认小数位影响（`¥1,234,567.89`）。

### 7.4 `reset-timer`

```js
const window = resolveUsageWindowWithFallback(data, undefined);
if (!window) return data.error ? getUsageErrorMessage(data.error)
                               : fmt(item.rawValue ? "[Loading]" : "[加载中]");   // fmt 标签为 "重置: "
if (display === "progress" || display === "progress-short") {
  const p = invert ? window.remainingPercent : window.elapsedPercent;
  return formatRawOrLabeledValue(item, "重置 ", `[${makeTimerProgressBar3(p, 32 或 16)}] ${p.toFixed(1)}%`);
}
if (absolute) {
  const s = formatUsageResetAt(data.sessionResetAt, compact, timezone, locale, hour12);   // weekday=false
  if (s) return fmt(s);
}
return fmt(formatUsageDuration(window.remainingMs, compact));
```

- `slider`、`slider-only` 对计时器无特殊含义，按 time 处理。
- progress 模式优先于 absolute。
- 窗口来自 block 回退时没有 `sessionResetAt`，absolute 模式会退回剩余时长（用例 absolute-07）。

### 7.5 `weekly-reset-timer`

与 7.4 相同，差别：

- 窗口：`weeklyResetAt` 的 7 天窗口，无回退；
- 标签 `周重置: ` / 进度条 `周重置 `；
- absolute 时传 `weekday` 开关：`formatUsageResetAt(data.weeklyResetAt, compact, timezone, locale, hour12, weekday)`；
- 剩余时长 `formatUsageDuration(remainingMs, compact, useDays = !hours)`；`hours` 在 absolute 成功时不起作用。

## 8. 外部依赖汇总

| 类型 | 内容 |
| --- | --- |
| 环境变量 | `HOME`（`os.homedir()`）、`CLAUDE_CONFIG_DIR`、`HTTPS_PROXY`、`TZ`（`timezone=local` 与无偏移日期解析）、`LANG`/`LC_ALL`（仅不受支持的 locale 回退） |
| 读文件 | `<claudeConfigDir>/.credentials.json`、`~/.cache/ccstatusline/usage.json`、`~/.cache/ccstatusline/usage.lock`、`~/.cache/ccstatusline/block-cache-<hash>.json`（经 jsonl-cache） |
| 写文件 | `usage.json`、`usage.lock`（写/删），`block-cache-<hash>.json`（经 jsonl-cache） |
| 命令 | 仅 macOS：`security find-generic-password -s <service> -w`、`security dump-keychain` |
| 网络 | `GET https://api.anthropic.com/api/oauth/usage`，见 4.4；只在缺字段且无新鲜缓存、有 token、无有效锁时发出 |
| 后台进程 | 无 |

## 9. Rust 实现要点

- 取数顺序必须保留：先读凭据算哈希，再看新鲜缓存（哈希参与判断），再看锁，最后才请求。
- 计划用系统 `curl` 发请求时，为了与 Node 行为一致：
  - token 不放在命令行参数里，用 `curl -K -` 从 stdin 传 `header = "Authorization: Bearer …"`；
  - 去掉 curl 默认头：`-H 'User-Agent:' -H 'Accept:'`，加 `-H 'anthropic-beta: oauth-2025-04-20'`；可用 `--http1.1`；
  - 代理只用 `HTTPS_PROXY`：设置时传 `--proxy <url>`，未设置时传 `--noproxy '*'`，并清除子进程环境中的 `https_proxy`、`ALL_PROXY`、`all_proxy`、`NO_PROXY`、`no_proxy`，避免 curl 自行读取；`HTTPS_PROXY` 不是合法 URL 时不调用 curl，直接按 `api-error`；
  - 超时近似为空闲 5 秒：`--connect-timeout 5 --speed-limit 1 --speed-time 5`；
  - 需要拿到状态码和 `Retry-After`：如 `-sS -D <header 文件或 fd> -o -` 或 `-w '%{http_code}'`；
  - curl 失败、非 200/429、200 空响应体 → `api-error`。
- 代理 CONNECT 非 200 时的回放行为（4.4 末尾）不必复现。
- 缓存与锁的写入格式要与原版一致，原版和 Rust 版可能在同一台机器上交替运行。
- f64 运算顺序保持原样（例如 remaining 先各自除 100），否则货币和百分比的边界值会不同。

## 10. 对照用例

用例位于 `tests/ccstatusline/cases/06-usage-*.json`，全部用原版跑过两遍，输出一致。凡涉及请求的用例都把 `HTTPS_PROXY` 设为 `http://127.0.0.1:9`（本机关闭端口）或非法 URL，不访问外网；凭据为假 token `fake-test-token`（哈希 `f107256e2eaaa3db`）。

| 前缀 | 覆盖 |
| --- | --- |
| `percent-01`–`08` | 四个百分比 widget 的 time/progress/progress-short/slider/slider-only、invert、cursor（窗口未开始/已结束）、rawValue、夹值、字符串数字、sonnet/opus 为 null、默认颜色与自定义样式、minimalistMode |
| `errors-01`–`13` | 无凭据、错误抑制、部分字段缺失、三种锁、旧格式锁、非法锁 error、过期锁后请求失败、非法代理 URL、空 token、resets_at 越界崩溃、`CLAUDE_CONFIG_DIR` |
| `cache-01`–`09` | 新鲜缓存、陈旧缓存、缺字段、带 error 的缓存、tokenHash 匹配/不匹配、锁+陈旧缓存、rate_limits 覆盖缓存、cursor 需求补取 |
| `extra-01`–`08` | 三个 extra widget、各类货币、half-expand 取整、remaining 下限、disabled 与 hideIfDisabled、缺字段 |
| `timer-01`–`06` | 剩余时长（整窗、0、天/时/分、compact、hours）、计时器进度条、slider 按 time、block-cache 回退 |
| `absolute-01`–`08` | UTC 八种格式、午夜/正午、指定时区、各 locale、`local`+`TZ`、非法时区/locale 回退、ar-SA、block 回退时退回时长、progress 优先 |

`timer-04`、`timer-05`、`timer-06`、`absolute-07` 在 setup 中按当前时间写缓存，留有至少 14 秒余量，输出稳定，因此未标记 volatile。

部分实测输出（`colorLevel: 0`，空格已被替换为 U+00A0，此处写作空格）：

| 用例 | 输出 |
| --- | --- |
| percent-01 | `会话: 23.4% \| 周用量: 0.3%` |
| percent-03 第 1 行 | `会话: [│███████████████░░░░░░░░░░░░░░░░] 50.0%` |
| errors-02 | `重置: [加载中] \| 周重置: [加载中] \| [Loading] \| [Loading]` |
| extra-01 第 1 行 | `超额已用: €1.01 \| 超额剩余: €9,999.00 \| 超额: 0.3%` |
| extra-06 | `超额剩余: F CFA 1,500.00` |
| timer-04 | `重置: 2时 30分 \| 重置: 2时30分 \| 周重置: 3天 4时 5分 \| 周重置: 3天4时5分 \| 周重置: 76时 5分` |
| absolute-03 第 1 行 | `重置: 2026-03-13 04:25 GMT+8 \| 重置: 2026-03-12 4:25 PM EDT \| 重置: 03-13 4:25 AM` |
| absolute-04 第 2 行 | `重置: 2026-03-12 5:05 A M CET \| …` |

## 11. 覆盖的 src 模块

- `src/utils/usage-types.ts`
- `src/utils/usage-fetch.ts`
- `src/utils/usage-windows.ts`
- `src/utils/usage.ts`（仅聚合初始化）
- `src/utils/usage-prefetch.ts`
- `src/utils/locales.ts`（渲染只用 `DEFAULT_RESET_LOCALE`）
- `src/utils/timezones.ts`（仅 TUI 选项，渲染不使用）
- `src/widgets/shared/usage-display.ts`
- `src/widgets/shared/extra-usage-disabled.ts`
- `src/widgets/shared/currency.ts`
- `src/widgets/shared/progress-bar.ts`（`makeTimerProgressBar2`，由本文 widget 使用）
- `src/widgets/SessionUsage.ts`、`WeeklyUsage.ts`、`WeeklySonnetUsage.ts`、`WeeklyOpusUsage.ts`
- `src/widgets/ExtraUsageUtilization.ts`、`ExtraUsageRemaining.ts`、`ExtraUsageUsed.ts`
- `src/widgets/BlockResetTimer.ts`、`WeeklyResetTimer.ts`
- 引用但不在本文展开：`src/utils/jsonl-cache.ts`（`getCachedBlockMetrics`）、`src/utils/claude-settings.ts`（`getClaudeConfigDir`）、`src/types/StatusJSON.ts`（`rate_limits` schema）、`https-proxy-agent`

## 12. 仍不确定的点

1. 非 en-US locale、以及 en-US 下第 6.3 节表外的时区缩写：逐字节一致需要与 Node 24 相同版本的 CLDR（48）数据。可选方案是只内置 en-US 时区缩写表 + 第 6.3 节 20 个常用 locale 的 dayPeriod/weekday/时区名规则，或引入 ICU4X 编译数据（增加可执行文件体积，但运行时内存影响较小）。需要实现阶段按内存目标取舍；未内置的 locale 无法保证一致。
2. Node 24 支持 `NODE_USE_ENV_PROXY=1` 让默认 agent 读取 `HTTPS_PROXY`/`NO_PROXY`；未设置 `HTTPS_PROXY` 时原版直连，设置了该变量且只有小写 `https_proxy` 时原版行为未验证。
3. `timeout: 5000` 是 socket 空闲超时，curl 无完全等价参数；慢速但持续传输的响应在两边的结果可能不同（极少见）。
4. macOS 钥匙串路径没有在本机验证（Linux 环境），描述来自源码。
5. 不受支持但语法合法的 locale 回退依赖 `LANG`，Rust 实现若不内置 CLDR 只能近似。
6. 未用真实 API 验证 `extra_usage` 的实际字段取值；源码把 `monthly_limit`、`used_credits` 除以 100 作为金额，推断单位为分。成功路径通过本地 MITM 代理模拟验证（请求头、缓存写入、锁删除均与本文一致）。
