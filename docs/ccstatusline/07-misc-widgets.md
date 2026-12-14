# 07 会话与其他组件（misc widgets）规格

对应 ccstatusline-zh 2.2.25（`dist/ccstatusline.js`，Node v24 运行）。本文覆盖 14 个 widget 的渲染逻辑及其读取的文件、环境变量和子进程，以及 `skills` 依赖的技能记录文件（含 `--hook` 写入格式）。

通用约定：

- widget 的 `render(item, context, settings)` 返回字符串或 `null`。返回 `null` 或空串时，renderer 把该 widget 视为未渲染（不输出、不参与分隔符）。颜色、粗体、padding、分隔符、截断、最终 `\x1b[0m` 前缀以及空格替换为 U+00A0 都由 renderer 处理，见 `02-render-*`。
- `context.isPreview` 只在 TUI 中为 true。所有 preview 分支、`getEditorDisplay`、`handleEditorAction`、`renderEditor`、`getCustomKeybinds`、`supportsColors`、`supportsRawValue`、`getDescription`、`getDisplayName`、`getCategory` 都只服务 TUI，Rust 实现可以忽略。
- `minimalistMode=true` 时，renderer 以 `{...item, rawValue: true}` 调用 render（见 `01-core-minimalist`），本文所有 “rawValue” 分支都受它影响。
- metadata 是 `Record<string,string>`，布尔开关只认字符串 `"true"`（`isMetadataFlagEnabled(item,key) => item.metadata?.[key] === "true"`）。
- `context.data` 是 stdin JSON 经 zod `StatusJSONSchema.safeParse` 之后的结果（见 `01-core-stdin-*`），字段类型已校验：`session_id`、`transcript_path`、`cwd`、`workspace.project_dir`、`workspace.current_dir`、`vim.mode` 只可能是 string 或缺失（`vim` 可为 `null`）。
- JS 字符串按 UTF-16 code unit 计长度和下标。凡是用到 `.length`、`[i]`、`substring` 的地方，Rust 实现必须按 UTF-16 code unit 计算，下文会逐处标出。
- JS `String.prototype.trim()` 去掉的字符集合与 Rust `str::trim()` 不同。JS 去掉：U+0009、U+000A、U+000B、U+000C、U+000D、U+0020、U+00A0、U+1680、U+2000–U+200A、U+2028、U+2029、U+202F、U+205F、U+3000、U+FEFF。Rust 的 `trim()` 多去 U+0085，少去 U+FEFF。下文所说的 “trim” 都指 JS 语义，需要单独实现 `js_trim`。

## 默认颜色

| type | 默认前景色 | rawValue 是否生效 |
|---|---|---|
| `session-name` | `cyan` | 是 |
| `claude-session-id` | `cyan` | 是 |
| `claude-account-email` | `blue` | 是 |
| `skills` | `magenta` | 是 |
| `vim-mode` | `green` | 否 |
| `sandbox-status` | `green` | 是 |
| `remote-control-status` | `blue` | 是 |
| `voice-status` | `magenta` | 是 |
| `free-memory` | `cyan` | 是 |
| `current-working-dir` | `blue` | 是 |
| `link` | `cyan` | 是 |
| `custom-text` | `white` | 否 |
| `custom-symbol` | `white` | 否 |
| `custom-command` | `white` | 否 |

`item.color` 覆盖默认色。`backgroundColor`、`bold`、`dim` 由 renderer 统一处理；只有 `custom-command` 在 `preserveColors=true` 时例外（见该节）。

## 共享：Claude 配置目录

源码 `src/utils/claude-settings.ts`。

```js
function getClaudeConfigDir() {
  const envConfigDir = process.env.CLAUDE_CONFIG_DIR;
  if (envConfigDir) {
    try {
      const resolvedPath = path9.resolve(envConfigDir);
      if (fs14.existsSync(resolvedPath)) {
        const stats = fs14.statSync(resolvedPath);
        if (stats.isDirectory()) return resolvedPath;
      } else {
        return resolvedPath;
      }
    } catch {}
  }
  return path9.join(os10.homedir(), ".claude");
}
function getClaudeJsonPath() {
  const configDir = getClaudeConfigDir();
  const envConfigDir = process.env.CLAUDE_CONFIG_DIR;
  if (envConfigDir && configDir === path9.resolve(envConfigDir)) {
    return path9.join(configDir, ".claude.json");
  }
  return path9.join(path9.dirname(configDir), ".claude.json");
}
```

规则：

1. `CLAUDE_CONFIG_DIR` 非空时，先 `path.resolve`（相对路径按进程 cwd 解析，词法规范化 `.`、`..`、重复 `/`，去掉末尾 `/`）。
   - 路径不存在（`existsSync` 跟随符号链接，悬空链接也算不存在）：直接用这个路径。
   - 存在且是目录（`statSync` 跟随链接）：用这个路径。
   - 存在但不是目录：回退到 `$HOME/.claude`。
2. 否则用 `os.homedir() + "/.claude"`。`os.homedir()` 在 Unix 上取 `$HOME`，`HOME` 未设置时取 passwd 记录。
3. `.claude.json` 路径：配置目录来自 `CLAUDE_CONFIG_DIR` 时为 `<dir>/.claude.json`；回退到 `$HOME/.claude` 时为 `$HOME/.claude.json`。

## 共享：分层 Claude settings（sandbox、voice）

```js
function getLayeredSettingsCandidatePathsByPriority(cwd2) {
  const userDir = getClaudeConfigDir();
  const projectDir = path9.join(cwd2, ".claude");
  const candidates = [
    path9.join(projectDir, "settings.local.json"),
    path9.join(projectDir, "settings.json"),
    path9.join(userDir, "settings.local.json"),
    path9.join(userDir, "settings.json")
  ];
  return Array.from(new Set(candidates));
}
```

`cwd2` 的来源（sandbox 与 voice 相同）：依次取 `data.workspace.project_dir`、`data.cwd`、`data.workspace.current_dir`，选第一个 “是字符串且 JS trim 后非空” 的值（原值不 trim）；都不满足时用进程 cwd（`process.cwd()`）。`path.join` 做词法规范化；相对路径按进程 cwd 读取。候选列表按字符串去重，保留首次出现的位置。

每一层的读取（`tryReadSandboxLayer` / `tryReadVoiceLayer`，`key` 分别为 `sandbox`、`voice`）：

| 情况 | fileExisted | enabled |
|---|---|---|
| `readFileSync` 失败且 `code === "ENOENT"` | false | undefined |
| `readFileSync` 失败且是其他错误（EISDIR、EACCES、ENOTDIR 等） | true | undefined |
| 内容不是合法 JSON，或顶层是 `null`（取属性抛 TypeError） | true | undefined |
| `parsed[key]` 为 `undefined` 或 `null` | true | undefined |
| `parsed[key]` 不是普通对象（布尔、数字、字符串、数组） | true | undefined |
| `parsed[key]` 是对象，`enabled` 缺失 | true | undefined |
| `parsed[key]` 是对象，`enabled` 不是布尔（如 `"true"`） | true | undefined |
| `parsed[key].enabled` 是布尔 | true | 该布尔值 |

zod 的 `z.object({enabled: z.boolean().optional()})` 允许对象带其他键。

汇总：按候选顺序遍历，第一个 `enabled !== undefined` 的层决定结果 `{enabled}`；都没有时，只要有任一层 `fileExisted`，结果为 `{enabled: false}`，否则为 `null`（widget 返回 null）。

注意 ENOTDIR：如果 `<cwd>/.claude` 是普通文件，读取 `<cwd>/.claude/settings.json` 报 ENOTDIR，这一层算作“文件存在”，最终可能显示“关闭”而不是隐藏。

## session-name

源码 `src/widgets/SessionName.ts`。

```js
const transcriptPath = context.data?.transcript_path;
if (!transcriptPath) return null;
try {
  const content = fs10.readFileSync(transcriptPath, "utf-8");
  const lines = content.split(`\n`);
  for (let i = lines.length - 1;i >= 0; i--) {
    const line = lines[i]?.trim();
    if (!line) continue;
    try {
      const entry = JSON.parse(line);
      if (entry.type === "custom-title" && entry.customTitle) {
        return item.rawValue ? entry.customTitle : `会话: ${entry.customTitle}`;
      }
    } catch {}
  }
} catch {}
return null;
```

- 输入：`data.transcript_path`（空串或缺失 → null）。读取整个文件（UTF-8，非法字节替换为 U+FFFD）。读取失败 → null。
- 按 `\n` 分行，从最后一行向前，每行 JS trim（因此兼容 CRLF），空行跳过；JSON 解析失败跳过；`JSON.parse` 结果为 `null` 时取 `.type` 抛错，同样跳过。
- 命中条件：`entry.type === "custom-title"` 且 `entry.customTitle` 为 JS 真值。空串、`0`、`false`、`null` 不命中，继续向前找。
- 输出：非 raw 为 `会话: <title>`，raw 为 `<title>`。
- `customTitle` 不是字符串时按 JS 转字符串：数字按 JS 数字格式（`42`），`true` → `true`，对象 → `[object Object]`，数组 → 元素以 `,` 连接（`[]` 为真值但转成空串：非 raw 输出 `会话: `；raw 时 render 返回空数组，renderer 仍会输出一对空的颜色码）。Claude Code 实际写入的总是字符串，这些只是边界行为。
- 内存：原版每次都把整个 transcript 读入内存。Rust 实现应从文件末尾按块倒序读取，找到第一条命中记录即停；语义上需要保证“最后一条满足条件的记录”与整文件扫描一致。

## claude-session-id

源码 `src/widgets/ClaudeSessionId.ts`。

- `data.session_id` 为空串或缺失 → null。
- 非 raw：`会话 ID: <session_id>`；raw：`<session_id>`。

## claude-account-email

源码 `src/widgets/ClaudeAccountEmail.ts`。

```js
try {
  const content = fs9.readFileSync(getClaudeJsonPath(), "utf-8");
  const data = JSON.parse(content);
  const email3 = data.oauthAccount?.emailAddress;
  if (typeof email3 !== "string" || email3.length === 0) return null;
  return item.rawValue ? email3 : `账户: ${email3}`;
} catch { return null; }
```

- 文件：`getClaudeJsonPath()`（见“Claude 配置目录”）。每次渲染都读一次，无缓存。
- 读取或解析失败、顶层为 `null`、`oauthAccount` 缺失或不是对象、`emailAddress` 不是非空字符串 → null。
- 非 raw：`账户: <email>`；raw：`<email>`。
- 内存：`~/.claude.json` 可能有数 MB（包含项目历史）。Rust 实现应流式解析，只提取 `oauthAccount.emailAddress`，其余用 `IgnoredAny` 跳过但仍校验 JSON 语法（原版对整份文件 `JSON.parse`，任何语法错误都返回 null）。重复键时 JS 取最后一个值，实现时需保持一致。

## skills

源码 `src/widgets/Skills.tsx`、`src/utils/skills.ts`（读取）、`src/utils/hook-handler.ts`（写入）。

### 数据文件

路径：`os.homedir() + "/.cache/ccstatusline/skills/skills-" + session_id + ".jsonl"`。与 `CLAUDE_CONFIG_DIR` 无关；`session_id` 原样拼接，不做转义。

主流程只在 `data.session_id` 为真值时读取（否则 `skillsMetrics = null`），并且无论配置里有没有 `skills` widget 都会读（Rust 实现可只在有 `skills` widget 时读取，输出不变）。

```js
function getSkillsMetrics(sessionId) {
  const filePath = getSkillsFilePath(sessionId);
  if (!fs17.existsSync(filePath)) return EMPTY;
  try {
    const invocations = fs17.readFileSync(filePath, "utf-8").trim().split(`\n`)
      .filter((line) => line.trim())
      .map((line) => { try { return JSON.parse(line); } catch { return null; } })
      .filter((e) => e !== null && typeof e.skill === "string" && typeof e.session_id === "string");
    if (invocations.length === 0) return EMPTY;
    const uniqueSkills = [];
    const seenSkills = new Set;
    for (let i = invocations.length - 1;i >= 0; i--) {
      const skill = invocations[i]?.skill;
      if (skill && !seenSkills.has(skill)) { seenSkills.add(skill); uniqueSkills.push(skill); }
    }
    return { totalInvocations: invocations.length, uniqueSkills,
             lastSkill: invocations[invocations.length - 1]?.skill ?? null };
  } catch { return EMPTY; }
}
// EMPTY = { totalInvocations: 0, uniqueSkills: [], lastSkill: null }
```

- 有效记录：JSON 对象，`skill` 是字符串，`session_id` 是字符串（不要求等于当前会话）。行本身不 trim 就交给 `JSON.parse`，JSON 允许的首尾空白（空格、`\t`、`\r`、`\n`）不影响解析。
- `totalInvocations` 包括 `skill === ""` 的记录；`uniqueSkills` 从最新到最旧去重，跳过空串；`lastSkill` 是最后一条有效记录的 skill（可能是空串）。
- 文件不存在、是目录或读取失败 → EMPTY。

### 渲染

item 字段：`rawValue`；metadata `mode`（`current` | `count` | `list`，其他值或缺失视为 `current`）、`hideWhenEmpty`（`"true"` 开启）、`listLimit`（仅 list 模式）。

`listLimit` 解析：`parseInt(metadata.listLimit ?? "0", 10)`，JS parseInt 语义（跳过前导空白，接受前缀数字如 `"2abc"` → 2），NaN 或负数取 0；0 表示不限制。

| mode | 条件 | 非 raw | raw |
|---|---|---|---|
| current | `lastSkill` 为真值 | `技能: <lastSkill>` | `<lastSkill>` |
| current | 否则，hideWhenEmpty | null | null |
| current | 否则 | `技能: 无` | `none` |
| count | hideWhenEmpty 且 total=0 | null | null |
| count | 否则 | `技能: <total>` | `<total>` |
| list | uniqueSkills 为空，hideWhenEmpty | null | null |
| list | uniqueSkills 为空 | `技能: 无` | `none` |
| list | 否则 | `技能: <列表>` | `<列表>` |

`total` 在 `skillsMetrics` 为 null 时取 0。`<列表>` = 前 `listLimit` 个（limit>0 时）以 `", "` 连接。

### `--hook` 写入（Claude Code hooks 调用）

TUI 在配置含 `skills` widget 时向 Claude 的 `settings.json` 写入两个 hook（`PreToolUse` matcher `Skill`、`UserPromptSubmit`），命令为 `<statusLine.command> --hook`，带 `_tag: "ccstatusline-managed"`。安装和同步 hook 属于 TUI，不在范围内，但 Rust 二进制需要支持 `--hook` 模式：

1. 参数中有 `--config <path>` 时先消费（只设置路径，不读也不创建配置文件）；有 `--hook` 时进入 hook 模式。
2. stdin 是 TTY 时不读，直接结束；否则读完整个 stdin。
3. 解析 JSON；失败、`session_id` 为假值时静默结束。
4. 技能名：
   - `hook_event_name === "PreToolUse"` 且 `tool_name === "Skill"`：`tool_input?.skill ?? ""`。
   - `hook_event_name === "UserPromptSubmit"`：`/^\/([a-zA-Z0-9_:-]+)(?:\s|$)/.exec(prompt ?? "")` 的第 1 组；`\s` 是 JS 语义（含 U+00A0、U+3000 等 Unicode 空白），`$` 只匹配字符串末尾。
   - 其他情况或技能名为假值：结束。
5. `mkdir -p ~/.cache/ccstatusline/skills`，以追加模式写入一行：`JSON.stringify({timestamp, session_id, skill, source}) + "\n"`。键顺序固定，`timestamp` 为 `new Date().toISOString()`（如 `2026-12-14T04:37:58.130Z`，毫秒精度，UTC），`source` 为 `hook_event_name`。
6. 所有错误都吞掉，无输出，退出码 0。

## vim-mode

源码 `src/widgets/VimMode.ts`。

item 字段：metadata `format`（`icon-dash-letter`（默认）| `icon-letter` | `icon` | `letter` | `word`，其他值按默认处理）、`nerdFont`。rawValue 不生效。

- `mode = data.vim?.mode`；为 undefined（`vim` 缺失、为 null，或 `mode` 缺失）→ null。
- `icon`：nerdFont 生效时为 U+E62B（``），否则为 `v`。nerdFont 只在 format 为 `icon-dash-letter`、`icon-letter`、`icon` 时生效（含按默认处理的未知 format）。
- `letter`：`NORMAL` → `N`，`INSERT` → `I`，否则 `mode[0] ?? mode`（第一个 UTF-16 code unit；空串得到空串）。

| format | 输出 |
|---|---|
| icon-dash-letter | `${icon}-${letter}` |
| icon-letter | `${icon} ${letter}` |
| icon | `${icon}` |
| letter | `${letter}` |
| word | `${mode}`（原样） |

`mode === ""` 时 `letter`、`word` 输出空串，widget 不显示；`icon-dash-letter` 输出 `v-`。

## sandbox-status

源码 `src/widgets/SandboxStatus.ts`，数据来自“分层 Claude settings”（key=`sandbox`）。

item 字段：`rawValue`；metadata `format`（`glyph`（默认）| `text` | `word`）、`nerdFont`（仅 glyph 生效）。

`config === null` → null。否则：

```js
function formatStatus2(enabled, format, nerdFont, rawValue) {
  const rawStateText = enabled ? "ON" : "OFF";
  const displayStateText = enabled ? "启用" : "关闭";
  const glyph = nerdFont ? enabled ? LOCK_NERD_FONT : UNLOCK_NERD_FONT : enabled ? DOT_ON : DOT_OFF;
  switch (format) {
    case "glyph": return rawValue ? glyph : `SB: ${glyph}`;
    case "text":  return rawValue ? rawStateText : `SB: ${displayStateText}`;
    case "word":  return rawValue ? rawStateText : `沙箱: ${displayStateText}`;
  }
}
```

字符：`DOT_ON` U+25CF `●`，`DOT_OFF` U+25CB `○`，`LOCK_NERD_FONT` U+F023，`UNLOCK_NERD_FONT` U+F09C。

## voice-status

源码 `src/widgets/VoiceStatus.ts`，数据来自“分层 Claude settings”（key=`voice`）。

item 字段：`rawValue`；metadata `format`（`icon`（默认）| `icon-text` | `text` | `word`）、`nerdFont`。nerdFont 生效条件：`format === "icon" || (format === "icon-text" && !item.rawValue)`（rawValue 取 minimalist 处理后的值）。

`config === null` → null。否则：

```js
function formatStatus(enabled, format, nerdFont, rawValue) {
  const stateText = rawValue ? enabled ? "on" : "off" : enabled ? "启用" : "关闭";
  const stateDot = enabled ? STATE_DOT_ON : STATE_DOT_OFF;
  const icon = nerdFont ? enabled ? MIC_NERD_FONT : MIC_SLASH_NERD_FONT : MIC_EMOJI;
  switch (format) {
    case "icon":      return nerdFont ? icon : rawValue ? stateDot : `${icon} ${stateDot}`;
    case "icon-text": return rawValue ? stateText : `${icon} ${stateText}`;
    case "text":      return stateText;
    case "word":      return rawValue ? stateText : `语音 ${stateText}`;
  }
}
```

字符：`MIC_EMOJI` U+1F3A4 `🎤`，`MIC_NERD_FONT` U+F130，`MIC_SLASH_NERD_FONT` U+F131，`STATE_DOT_ON` U+25C9 `◉`，`STATE_DOT_OFF` U+25CB `○`。

## remote-control-status

源码 `src/widgets/RemoteControlStatus.ts`、`claude-settings.ts` 的 `getRemoteControlStatus`。

数据：

```js
function getRemoteControlStatus(sessionId) {
  if (!sessionId) return null;
  const sessionsDir = path9.join(getClaudeConfigDir(), "sessions");
  let entries;
  try { entries = fs14.readdirSync(sessionsDir); } catch { return null; }
  for (const entry of entries) {
    if (!entry.endsWith(".json")) continue;
    let content;
    try { content = fs14.readFileSync(path9.join(sessionsDir, entry), "utf-8"); } catch { continue; }
    let parsed;
    try { parsed = JSON.parse(content); } catch { continue; }
    const result2 = RemoteSessionFileSchema.safeParse(parsed);
    if (!result2.success || result2.data.sessionId !== sessionId) continue;
    const bridge = result2.data.bridgeSessionId;
    return { enabled: typeof bridge === "string" && bridge.length > 0 };
  }
  return null;
}
// RemoteSessionFileSchema = z.object({ sessionId: z.string().optional(), bridgeSessionId: z.string().nullable().optional() })
```

- 目录：`<Claude 配置目录>/sessions`。
- Node 的 `readdirSync` 结果按文件名字节序（`strcmp`）排序（已实测：`10.json` 排在 `9.json` 前）。Rust 的 `read_dir` 无序，必须先排序再遍历。
- 跳过：不以 `.json` 结尾、读取失败（含同名目录）、非法 JSON、不是对象、`sessionId` 存在但不是字符串、`bridgeSessionId` 不是字符串/null/缺失（例如数字）的文件。
- 第一个 `sessionId === data.session_id` 的文件决定结果：`bridgeSessionId` 为非空字符串 → 启用，否则关闭。没有匹配 → null。
- 内存：Claude Code 每个进程一个 session 文件，文件很小；逐个读取即可，不需要缓存。

item 字段：`rawValue`；metadata `format`（`icon`（默认）| `icon-text` | `text` | `word` | `label-check` | `label-mark`）、`nerdFont`，生效条件同 voice-status。

```js
function formatStatus3(enabled, format, nerdFont, rawValue) {
  const stateText = rawValue ? enabled ? "on" : "off" : enabled ? "启用" : "关闭";
  const stateDot = enabled ? STATE_DOT_ON2 : STATE_DOT_OFF2;
  const icon = nerdFont ? enabled ? SATELLITE_NERD_FONT : SATELLITE_SLASH_NERD_FONT : SATELLITE_EMOJI;
  switch (format) {
    case "icon":        return nerdFont ? icon : rawValue ? stateDot : `${icon} ${stateDot}`;
    case "icon-text":   return rawValue ? stateText : `${icon} ${stateText}`;
    case "text":        return stateText;
    case "word":        return rawValue ? stateText : `远程 ${stateText}`;
    case "label-check": return rawValue ? enabled ? CHECK_EMOJI : CROSS_EMOJI : `远程 ${enabled ? CHECK_EMOJI : CROSS_EMOJI}`;
    case "label-mark":  return rawValue ? enabled ? CHECK_MARK : CROSS_MARK : `远程 ${enabled ? CHECK_MARK : CROSS_MARK}`;
  }
}
```

字符：`SATELLITE_EMOJI` U+1F4E1 `📡`，`SATELLITE_NERD_FONT` U+F1EB，`SATELLITE_SLASH_NERD_FONT` U+F6AC，`STATE_DOT_ON2` U+25C9 `◉`，`STATE_DOT_OFF2` U+25CB `○`，`CHECK_EMOJI` U+2705 `✅`，`CROSS_EMOJI` U+274C `❌`，`CHECK_MARK` U+2713 `✓`，`CROSS_MARK` U+2717 `✗`。

## free-memory

源码 `src/widgets/FreeMemory.ts`。

- `total = os.totalmem()`；`used`：
  - Linux：`total - os.freemem()`。libuv 的实现：`totalmem` = `/proc/meminfo` 中 `MemTotal:` 的 kB 值 × 1024（读不到或为 0 时用 `sysinfo().totalram * mem_unit`）；`freemem` = `MemAvailable:` × 1024（读不到或为 0 时用 `sysinfo().freeram * mem_unit`）。不考虑 cgroup 限制。已对照本机 `/proc/meminfo` 验证。
  - macOS：执行 `vm_stat`（execSync，无超时，utf8），第一行匹配 `/page size of (\d+) bytes/`，再逐行取 `/Pages active:\s+(\d+)/` 与 `/Pages wired down:\s+(\d+)/`（多次出现取最后一次），`used = (active + wired) * pageSize`；命令失败或第一行无页大小时退回 `total - freemem`。
- 输出：`内存: <used>/<total>`，raw 为 `<used>/<total>`。

```js
function formatBytes(bytes) {
  const GB = 1024 ** 3, MB = 1024 ** 2, KB = 1024;
  if (bytes >= GB) return `${(bytes / GB).toFixed(1)}G`;
  if (bytes >= MB) return `${(bytes / MB).toFixed(0)}M`;
  if (bytes >= KB) return `${(bytes / KB).toFixed(0)}K`;
  return `${bytes}B`;
}
```

取整：JS `toFixed` 在恰好一半时向上取整（按被除数的精确值），Rust `format!("{:.1}")` 是四舍六入五成双，不能直接用。因为除数是 2 的幂，`bytes / GB` 是精确值，可以用整数运算得到完全一致的结果：

- G：`n = (20*bytes + 2^30) / 2^31`（整除），输出 `n/10` + `.` + `n%10` + `G`。
- M：`n = (2*bytes + 2^20) / 2^21`，输出 `n` + `M`。
- K：`n = (2*bytes + 2^10) / 2^11`，输出 `n` + `K`。
- 否则 `bytes` + `B`。

注意阈值判断用原始字节数，所以 `1023.6M` 这类值会显示为 `1024M`，而不是 `1.0G`。

用例 `07-misc-free-memory-01` 依赖机器内存，标为 volatile。

## current-working-dir

源码 `src/widgets/CurrentWorkingDir.tsx`、`src/widgets/shared/symbol-override.tsx`。

item 字段：`rawValue`；`character`（符号前缀，默认 `""`）；metadata `segments`、`fishStyle`（`"true"`）、`abbreviateHome`（`"true"`）。

```js
const segments = item.metadata?.segments ? parseInt(item.metadata.segments, 10) : undefined;
const fishStyle = item.metadata?.fishStyle === "true";
const abbreviateHome = item.metadata?.abbreviateHome === "true";
const symbolPrefix = formatSymbolPrefix(item, "");   // character 非空时为 `${character} `，否则 ""
const cwd2 = context.data?.cwd;
if (!cwd2) return null;
let displayPath = cwd2;
if (fishStyle) {
  displayPath = this.abbreviatePath(cwd2);
} else {
  if (abbreviateHome) displayPath = this.abbreviateHomeDir(displayPath);
  if (segments && segments > 0) {
    const useBackslash = displayPath.includes("\\") && !displayPath.includes("/");
    const outSep = useBackslash ? "\\" : "/";
    const pathParts = displayPath.split(/[\\/]+/);
    const filteredParts = pathParts.filter((part) => part !== "");
    if (filteredParts.length > segments) {
      const selectedSegments = filteredParts.slice(-segments);
      const prefix = displayPath.startsWith("~") ? `~${outSep}` : "";
      displayPath = prefix + "..." + outSep + selectedSegments.join(outSep);
    }
  }
}
return item.rawValue ? `${symbolPrefix}${displayPath}` : `${symbolPrefix}cwd: ${displayPath}`;
```

- 只用 `data.cwd`（不用 workspace）。空串或缺失 → null。
- `segments`：JS `parseInt(s, 10)`（跳过前导空白，可选正负号，取前缀数字；`"2x"` → 2，`"abc"` → NaN）。空串视为未设置；NaN、0、负数都不生效。
- abbreviateHome（`abbreviateHomeDir`）：`home = os.homedir()`；路径等于 home → `~`；以 home 开头且下一个字符是 `/` 或 `\` → `~` + 剩余部分；否则不变。
- segments 截取时，`~` 本身也算一段：`~/a/b/c` 取 2 段 → `~/.../b/c`，取 3 段 → `~/.../a/b/c`（比原路径更长），取 4 段 → 不变。前缀 `~` 判断看的是处理后的字符串是否以 `~` 开头，不区分来源。段数不超过时保留原样（包括末尾 `/`、重复 `/`）。
- fishStyle 优先，此时忽略 abbreviateHome 和 segments：

```js
abbreviatePath(path8) {
  const homeDir = os7.homedir();
  const useBackslash = path8.includes("\\") && !path8.includes("/");
  const sep2 = useBackslash ? "\\" : "/";
  let normalizedPath = path8;
  if (path8.startsWith(homeDir)) normalizedPath = "~" + path8.slice(homeDir.length);
  const parts = normalizedPath.split(/[\\/]+/).filter((part) => part !== "");
  const abbreviated = parts.map((part, index) => {
    if (index === 0 || index === parts.length - 1) return part;
    if (part.startsWith(".") && part.length > 1) return "." + (part[1] ?? "");
    return part[0];
  });
  if (normalizedPath.startsWith("~")) return abbreviated.join(sep2);
  else if (normalizedPath.startsWith("/")) return sep2 + abbreviated.join(sep2);
  else return abbreviated.join(sep2);
}
```

  - home 前缀替换没有边界检查：home=`/h/u` 时 `/h/ux/aa/bb/cc` → `~x/a/b/cc`。
  - `part[0]`、`part[1]` 是 UTF-16 code unit。段以非 BMP 字符（emoji）开头时得到孤立的高代理项，`console.log` 以 UTF-8 输出时变成 U+FFFD（`EF BF BD`）。已实测：`/a/😀x/.😀y/z` → `/a/\uFFFD/.\uFFFD/z`。中文等 BMP 字符正常取第一个字。
  - 只有反斜杠的路径（Windows）用 `\` 连接：`C:\Users\dev\Documents\proj` → `C:\U\d\D\proj`。
  - `/` → parts 为空 → 输出 `/`。

## link

源码 `src/widgets/Link.tsx`、`src/utils/hyperlink.ts`。

item 字段：`rawValue`；metadata `url`、`text`。

```js
function getLinkLabel(item) {
  const url2 = item.metadata?.url?.trim() ?? "";
  const metadataText = item.metadata?.text?.trim();
  const label = metadataText && metadataText.length > 0 ? metadataText : url2.length > 0 ? url2 : "无 URL";
  return { url: url2, label };
}
function withEmojiPrefix(label, rawValue) { return rawValue ? label : `\uD83D\uDD17 ${label}`; }
function isValidLinkUrl(url2) {
  try {
    const parsed = new URL(url2);
    if (parsed.protocol === "http:" || parsed.protocol === "https:") return true;
    return parsed.protocol === "file:" && parsed.pathname.length > 0 && parsed.pathname !== "/";
  } catch { return false; }
}
render(item) {
  const { url: url2, label } = getLinkLabel(item);
  const displayText = withEmojiPrefix(label, item.rawValue);
  if (!url2 || !isValidLinkUrl(url2)) return displayText;
  return renderOsc8Link(new URL(url2).href, displayText);
}
function renderOsc8Link(url2, text) {
  return `\x1B]8;;${stripControlChars(url2)}\x1B\\${stripControlChars(text)}\x1B]8;;\x1B\\`;
}
```

- `url`、`text` 先做 JS trim。`label`：text 非空用 text，否则 url 非空用 url，否则 `无 URL`。非 raw 前加 `🔗 `（U+1F517 + 空格）。
- URL 按 WHATWG URL 标准解析（Rust 可用 `url` crate），协议为 `http:`、`https:`，或 `file:` 且 pathname 不是 `/` 时有效。有效时输出 OSC 8：`ESC ] 8 ; ; <href> ESC \ <text> ESC ] 8 ; ; ESC \`；`href` 是规范化后的 URL（例如 `https://Example.COM` → `https://example.com/`，`HTTP://example.com:80/x/../y` → `http://example.com/y`，路径中的空格编码为 `%20`）。label 仍是 trim 后的原始字符串，不规范化。
- `stripControlChars` 按码点删除 U+0000–U+001F 与 U+007F–U+009F，只用于有效 URL 分支；无效 URL 时原样返回 displayText。
- OSC 序列在宽度计算、截断中的处理见 `02-render-*` 和 `src/utils/ansi.ts`。

## custom-text

源码 `src/widgets/CustomText.tsx`。`render` 返回 `item.customText ?? ""`，原样输出（不 trim，内容中的 ANSI 序列也原样保留）。未设置或空串时不显示。rawValue 不生效。

## custom-symbol

源码 `src/widgets/CustomSymbol.tsx`。`render` 返回 `item.customSymbol ?? ""`。TUI 编辑器只允许输入一个字素，但渲染时不截断，配置里写多少输出多少。rawValue 不生效。

## custom-command

源码 `src/widgets/CustomCommand.tsx`。

item 字段：`commandPath`（shell 命令字符串）、`timeout`（毫秒，默认 1000）、`maxWidth`、`preserveColors`。

```js
} else if (item.commandPath && context.data) {
  try {
    const timeout = item.timeout ?? 1000;
    const jsonInput = JSON.stringify(context.data);
    let output = execSync2(item.commandPath, {
      encoding: "utf8", input: jsonInput, timeout,
      stdio: ["pipe", "pipe", "ignore"], env: process.env, windowsHide: true
    }).trim();
    if (!item.preserveColors) output = getVisibleText(output);
    if (item.maxWidth && output.length > item.maxWidth) {
      output = output.substring(0, item.maxWidth - 3) + "...";
    }
    return output || null;
  } catch (error51) {
    if (error51 instanceof Error) {
      const execError = error51;
      if (execError.code === "ENOENT") return "[命令未找到]";
      else if (execError.code === "ETIMEDOUT") return "[超时]";
      else if (execError.code === "EACCES") return "[权限不足]";
      else if (execError.signal) return `[Signal: ${execError.signal}]`;
      else if (execError.status !== undefined) return `[Exit: ${execError.status}]`;
    }
    return "[错误]";
  }
}
return null;
```

### 执行方式

- `commandPath` 为空串或缺失 → null。
- 子进程：`/bin/sh -c <commandPath>`（Node execSync 在 Unix 上的默认 shell；本机 `/bin/sh` 是 dash）。工作目录是 ccstatusline 进程自己的 cwd（Claude Code 启动 statusLine 时的目录），不是 `data.cwd`。环境变量完整继承进程环境。
- stdin：写入 `JSON.stringify(context.data)` 后关闭。stderr 丢弃。
- stdout：按字节收集，上限 `maxBuffer` = 1048576 字节（execSync 默认）。实测输出恰好 1048576 字节正常，1048577 字节时 Node 用 SIGTERM 杀掉 sh，结果为 `[Signal: SIGTERM]`（错误码 ENOBUFS 不在判断列表里，后面按 signal 判断；如果子进程忽略 SIGTERM 正常退出，则按 status 输出 `[Exit: <status>]`，即使 status 为 0）。
- 解码：UTF-8，非法字节替换为 U+FFFD。

### stdin JSON 的精确内容

`context.data` 是 zod 解析后的对象，不是原始 stdin：

- 顶层是 `looseObject`：schema 中声明的键按 schema 顺序输出（只输出输入中出现的键），未声明的顶层键保留并按输入顺序追加在后面。
- 嵌套对象（`model` 对象、`workspace`、`output_style`、`effort`、`cost`、`context_window`、`context_window.current_usage` 对象、`vim`、`worktree`、`rate_limits` 及其各周期）是普通 `z.object`：只保留 schema 中声明的键，并按 schema 顺序输出，未知键被删除（例如 `workspace.added_dirs`）。
- 数值字段使用 `CoercedNumberSchema`：字符串先 trim，非空且 `Number()` 为有限数时转为数字（`"1.50"` → `1.5`，`" 12e3 "` → `12000`）。
- 序列化是 JS `JSON.stringify`：无空白，数字用 JS 最短格式（`1.0` → `1`），字符串只转义 `"`、`\`、控制字符（`\b\f\n\r\t` 用短形式，其余 `\u00XX` 小写十六进制），非 ASCII 原样输出。
- schema 键顺序：`hook_event_name, session_id, transcript_path, cwd, model{id, display_name}, workspace{current_dir, project_dir}, version, output_style{name}, effort{level}, cost{total_cost_usd, total_duration_ms, total_api_duration_ms, total_lines_added, total_lines_removed}, context_window{context_window_size, total_input_tokens, total_output_tokens, current_usage{input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens}, used_percentage, remaining_percentage}, vim{mode}, worktree{name, path, branch, original_cwd, original_branch}, rate_limits{five_hour, seven_day, seven_day_sonnet, seven_day_opus}`（各周期为 `{used_percentage, resets_at}`）。

用例 `07-misc-custom-command-02` 的实测输出：

```json
{"hook_event_name":"Status","session_id":"s1","cwd":"$WORK","model":{"id":"claude-opus","display_name":"Opus"},"workspace":{"current_dir":"$WORK","project_dir":"$WORK"},"cost":{"total_cost_usd":1.5,"total_duration_ms":12000},"context_window":{"current_usage":{"input_tokens":5},"used_percentage":null},"vim":null,"rate_limits":{"five_hour":{"used_percentage":42.5,"resets_at":1700000000}},"zzz_extra":{"keep":true,"n":1}}
```

Rust 实现应在解析 stdin 时保留这个规范化结果（或单独实现序列化），不能直接转发原始 stdin。

### 超时

- `timeout` 必须是非负整数。小数（如 `1.5`）或负数时 Node 在启动子进程前抛 `ERR_OUT_OF_RANGE`，结果为 `[错误]`。`0` 表示不限时。
- 计时从启动开始，到“进程退出且 stdout 管道 EOF”为止。到期时 Node 向 sh 发送 SIGTERM，立即关闭管道，不等待孙进程，结果为 `[超时]`，已收到的输出全部丢弃。
  - 实测：`sleep 2; echo x`、timeout 200 → 约 0.2 秒返回 `[超时]`。
  - 实测：`(sleep 2 &) ; echo bg`、timeout 300 → sh 已正常退出，但后台进程仍占用 stdout，到期判为 `[超时]`。
  - 实测：`trap '' TERM; sleep 1.5`、timeout 300 → `[超时]`（错误码 ETIMEDOUT 优先于 signal/status）。
- Rust 实现：sh 在独立进程组中运行。spawn 后写 stdin、读 stdout 直到 EOF，同时等待进程；截止时间到达时向整个进程组发 SIGKILL，回收 sh 后立即返回 `[超时]`。与原版不同，忽略 SIGTERM 的 sh 和仍占用管道的后台孙进程都会被结束，不留下孤儿进程；输出与原版相同。
- stdout 超过 maxBuffer 时，Rust 同样发 SIGTERM，但发给整个进程组（管道中的其他命令一并结束），sh 的退出方式决定结果，与原版相同。
- 状态栏进程收到 SIGTERM、SIGINT 或 SIGHUP（如 Claude Code 取消上一次运行）时，先把信号转发给运行中命令的进程组再退出；否则独立进程组中的命令收不到 Claude Code 发给状态栏进程组的 SIGTERM。

### 结果映射

| 情况 | 输出 |
|---|---|
| 启动失败 ENOENT（`/bin/sh` 不存在） | `[命令未找到]` |
| 超时 | `[超时]` |
| 启动失败 EACCES | `[权限不足]` |
| 被信号终止 | `[Signal: <信号名>]`，如 `SIGKILL`、`SIGTERM` |
| 非零退出 | `[Exit: <code>]`（命令不存在时 sh 返回 127 → `[Exit: 127]`） |
| timeout 非法等其他错误 | `[错误]` |
| 退出码 0 | 处理 stdout |

### 输出处理（退出码 0）

1. JS trim。
2. 非 preserveColors：`getVisibleText` 删除所有转义序列（`src/utils/ansi.ts` 的 `parseEscapeSequence`：`ESC [` CSI、`ESC ]` OSC（以 BEL、`ESC \` 或 U+009C 结束）、`ESC` 加任意一个字符、C1 的 U+009B CSI 与 U+009D OSC），删除后不再 trim。
3. `maxWidth` 为真值且 `output.length`（UTF-16 长度，preserveColors 时包含转义序列）大于 `maxWidth`：取前 `maxWidth - 3` 个 UTF-16 code unit（负数按 0，小数向零取整）再加 `...`。所以 `maxWidth` 为 1 或 2 时结果只有 `...`；中文 `中文字符测试`、maxWidth 5 → `中文...`。
4. 结果为空串 → null。
5. 内部换行不处理，原样进入状态行（实测 `echo a; echo b` 输出跨两行）。

### preserveColors 在 renderer 中的特殊处理

细节见 `02-render-*`，这里只列与本 widget 相关的规则：

- 非 powerline：内容原样输出，不加前景色、背景色、粗体、dim；若 `maxWidth > 0` 且可见宽度大于 `maxWidth`，用 `truncateStyledText(content, maxWidth, {ellipsis: false})` 再截断一次。由于第 3 步已按含转义序列的长度截断，实测 `\x1b[31mredredred\x1b[0m`、maxWidth 12 → `\x1b[31mredr...`（结尾没有 reset）。
- powerline：不应用主题前景色、粗体、dim 和渐变，但应用背景色；设置了 `overrideForegroundColor`（非 `none`）时先用 `/\x1b\[[0-9;]*m/g` 删除内容中的 SGR 序列。

## 用例

| 文件 | 覆盖点 |
|---|---|
| `07-misc-session-name-01..05` | 倒序查找、空 title 跳过、非法行、raw、minimalist、非字符串 title、文件不存在、CRLF |
| `07-misc-claude-session-id-01..02` | label/raw、自定义颜色、空 session_id |
| `07-misc-claude-account-email-01..05` | `$HOME/.claude.json`、`CLAUDE_CONFIG_DIR` 为目录/文件/不存在、空邮箱 |
| `07-misc-skills-01..04` | 三种模式、raw、listLimit、未知 mode、无效行过滤、空数据、hideWhenEmpty、无 session_id、空串 skill |
| `07-misc-vim-mode-01..05` | 五种 format × nerdFont、未知 format、NORMAL/INSERT/其他模式、vim=null、空 mode |
| `07-misc-sandbox-status-01..07` | 三种 format × raw × nerdFont、分层优先级、跳过无效层、无文件、非法 JSON、cwd 来源优先级、`CLAUDE_CONFIG_DIR` |
| `07-misc-voice-status-01..04` | 四种 format × raw × nerdFont、null 层、无文件、非对象 voice |
| `07-misc-remote-control-status-01..03` | 六种 format × raw × nerdFont、文件名排序、跳过无效文件、无匹配 |
| `07-misc-free-memory-01` | 格式（volatile） |
| `07-misc-current-working-dir-01..11` | 符号前缀、abbreviateHome 边界、segments（含 `~` 段、非法值）、fishStyle、Windows 路径、相对路径、非 BMP 字符、根目录 |
| `07-misc-link-01..02` | OSC 8、URL 规范化、raw、file URL、无效协议、无 URL、空白 text |
| `07-misc-custom-text-01`、`07-misc-custom-symbol-01` | 原样输出、未设置、颜色 |
| `07-misc-custom-command-01..07` | trim、去 ANSI、多行、stderr、环境变量、stdin JSON 规范化、maxWidth、preserveColors、退出码、信号、超时、非法 timeout、进程 cwd、后台进程占用管道 |
| `07-misc-minimalist-01` | minimalistMode 对本组 widget 的影响 |

所有用例都设置了 `CCSTATUSLINE_WIDTH`：原版会沿父进程链查找 TTY 宽度（`ps -o tty=`），不设置时结果取决于运行测试的终端。`07-misc-custom-command-06` 假设原版进程的 cwd 是 `$WORK`。

## 覆盖的 src 模块

- `src/widgets/SessionName.ts`
- `src/widgets/ClaudeSessionId.ts`
- `src/widgets/ClaudeAccountEmail.ts`
- `src/widgets/Skills.tsx`
- `src/utils/skills.ts`
- `src/utils/hook-handler.ts`（`--hook` 写入）
- `src/widgets/VimMode.ts`
- `src/widgets/SandboxStatus.ts`
- `src/widgets/RemoteControlStatus.ts`
- `src/widgets/VoiceStatus.ts`
- `src/widgets/FreeMemory.ts`
- `src/widgets/CurrentWorkingDir.tsx`
- `src/widgets/shared/symbol-override.tsx`（`formatSymbolPrefix`）
- `src/widgets/Link.tsx`
- `src/utils/hyperlink.ts`（`renderOsc8Link`、`stripControlChars`）
- `src/widgets/CustomText.tsx`
- `src/widgets/CustomSymbol.tsx`
- `src/widgets/CustomCommand.tsx`
- `src/utils/claude-settings.ts`（`getClaudeConfigDir`、`getClaudeJsonPath`、分层 settings、`getRemoteControlStatus`）
- `src/widgets/shared/metadata.ts`（`isMetadataFlagEnabled`）

## 仍不确定的点

1. stdin 中的 JSON 字符串含孤立代理项转义（如 `"\ud800"`）时，JS `JSON.parse` 接受，`serde_json` 默认报错；影响 session-name、skills、remote-control、sandbox/voice 设置文件和 `~/.claude.json` 的读取结果。实际数据中很少出现，未实测。
2. custom-command 的 stdin JSON 超过管道缓冲（约 64 KiB）且命令不读 stdin 时，Node 的 EPIPE 处理方式未验证；正常状态 JSON 只有几 KB。
3. `HOME` 设为空串时 `os.homedir()` 的返回值（以及 abbreviateHome/fishStyle 的结果）未验证。
4. macOS 的 `vm_stat` 分支无法在本机验证，只依据源码描述。
5. `--hook` 由 TUI 按 `statusLine.command` 生成。如果 statusLine 改为 Rust 二进制，需要重新用 TUI 同步 hook，或让 Rust 二进制兼容原命令名，否则技能记录仍由原版写入（文件格式相同，不影响读取）。
6. `url` crate 与 Node 的 WHATWG URL 实现可能在 IDNA 等少见输入上有差异，只验证了用例中的常见形式。
