# 02 渲染引擎：颜色、宽度、截断、普通模式与 powerline

本文描述 ccstatusline-zh 2.2.25 把各 widget 的文本拼成状态行的全部规则，目标是让 Rust 实现逐字节一致。约定：

- `\x1b` 表示 ESC，`NBSP` 表示 U+00A0（UTF-8 `C2 A0`），`` 等为 Powerline 私有区字符。
- 原版字符串是 UTF-16。本文所说“字符”指 Unicode 码点；只有明确写 `.length` 的地方按 UTF-16 码元计数。
- 主流程（配置加载、`renderMultipleLines` 的数据准备、updatemessage、hook 同步）见 `01-core-config-main.md` §4–§5。本文只重复与输出字节直接相关的部分。
- 各 widget 的 `render()` 文本和 `getDefaultColor()` 见对应 widget 规格；渲染器只依赖这两个方法。

```mermaid
flowchart TD
    A[settings + context] --> B[preRenderAllWidgets：每个 item 调一次 render]
    B --> C[calculateMaxWidthsFromPreRendered：autoAlign 列宽]
    C --> D{逐行 renderStatusLine}
    D -->|powerline.enabled| E[renderPowerlineStatusLine]
    D -->|否则| F[普通模式]
    E --> G[行文本]
    F --> G
    G --> H{getVisibleText 后 JS trim 为空?}
    H -->|是| I[跳过，不推进全局序号]
    H -->|否| J[可选配置错误徽标；U+0020→NBSP；前缀 \x1b[0m；console.log 加 \n]
    J --> K[推进 separator/端帽/主题色全局序号]
```

## 1. 输入

### 1.1 settings 中与渲染有关的字段

zod 解析后的值（缺省值已填充）。

| 字段 | 类型 / 缺省 | 用途 |
| --- | --- | --- |
| `lines` | `WidgetItem[][]`，至少 1 行 | 每行的 item 列表 |
| `colorLevel` | `0\|1\|2\|3`，缺省 `2` | 颜色级别，见 §3.1 |
| `flexMode` | `"full"\|"full-minus-40"\|"full-until-compact"`，缺省 `"full-minus-40"` | 有效宽度，见 §6.2 |
| `compactThreshold` | number 1–99，缺省 `60` | `full-until-compact` 阈值 |
| `defaultSeparator` | string，可缺 | 普通模式自动分隔符 |
| `defaultPadding` | string，可缺（视为 `""`） | 每个 widget 两侧的填充 |
| `defaultPaddingSide` | `"both"\|"left"\|"right"`，缺省 `"both"` | 填充的边 |
| `inheritSeparatorColors` | bool，缺省 `false` | 普通模式分隔符继承前一个 widget 的颜色 |
| `overrideForegroundColor` | string，可缺 | 前景覆盖；`"none"` 等于未设；可为 `gradient:` |
| `overrideBackgroundColor` | string，可缺 | 背景覆盖，仅普通模式生效；`"none"` 等于未设 |
| `globalBold` | bool，缺省 `false` | 所有 widget/分隔符加粗 |
| `minimalistMode` | bool，缺省 `false` | 预渲染时强制 `rawValue: true` |
| `powerline.enabled` | bool，缺省 `false` | 选择 powerline 渲染 |
| `powerline.separators` | string[]，缺省 `[""]` | 分隔符序列，按全局序号循环 |
| `powerline.separatorInvertBackground` | bool[]，缺省 `[false]` | 与 separators 同下标；缺项为 `false` |
| `powerline.startCaps` / `endCaps` | string[]，缺省 `[]` | 段首/段尾端帽，按段号循环 |
| `powerline.theme` | string，可缺 | 主题名；缺失、`"custom"` 或未知名都表示不用主题 |
| `powerline.autoAlign` | bool，缺省 `false` | 跨行按列对齐 |
| `powerline.continueThemeAcrossLines` | bool，缺省 `false` | 主题色序号跨行延续 |

注意 JS 的真值判断：`defaultSeparator: ""`、`defaultPadding: ""`、`overrideForegroundColor: ""` 都等同未设置。

### 1.2 WidgetItem 字段（渲染器读取的部分）

| 字段 | 说明 |
| --- | --- |
| `type` | `"separator"`、`"flex-separator"` 由渲染器处理；其他交给 widget 注册表（`git-pr` 是 `git-review` 的别名）。未知类型渲染为空串 |
| `color` | 前景色。缺失时用 widget 的 `getDefaultColor()`。**空串 `""` 不回退**，表示无前景色（用例 `colors-05`）。Rust 必须区分“缺失”和“空串” |
| `backgroundColor` | 背景色，同样按真值判断 |
| `bold` | bool；`settings.globalBold` 为真时视为 true |
| `dim` | `true` 或 `"parens"`；`"parens"` 只把圆括号片段变暗（§3.5） |
| `character` | separator 的字符；也被部分 widget 当作符号覆盖（§11.2） |
| `merge` | `true` 或 `"no-padding"`（真值即可合并） |
| `excludeFromAutoAlign` | true 时本行在此 widget 处停止 autoAlign |
| `preserveColors` | 仅对 `custom-command` 生效：保留命令输出的 SGR |
| `maxWidth` | `custom-command` + `preserveColors` 在普通模式的截断宽度（§8.3）；其他 widget 自行使用（§11.1） |
| `rawValue`、`metadata` | 由 widget 自行解释；`minimalistMode` 强制 `rawValue: true` |
| `hide`、`id`、`timeout`、`commandPath`、`customText`、`customSymbol` | 渲染器不读 |

### 1.3 stdin 与环境变量

- stdin：渲染器本身只在 `flexMode = "full-until-compact"` 时读取上下文百分比（§6.2），其余字段全部经 widget 使用。
- `CCSTATUSLINE_WIDTH`：终端宽度覆盖（§6.1）。
- `TERM`、`COLUMNS`：只经 `tput cols` 间接影响宽度（§6.1 第 3 步）。
- `CCSTATUSLINE_CONTEXT_SIZE_FALLBACK`：影响上下文百分比的窗口大小回退值（见 `04-context-tokens.md`）。
- `FORCE_COLOR`、`NO_COLOR`、`--color` 等 chalk 的探测结果会被 `source_default.level = settings.colorLevel` 覆盖，对输出没有影响。

## 2. 主流程中与输出字节有关的部分

完整代码见 `01-core-config-main.md` §5.3。要点：

1. `source_default.level = settings.colorLevel; updateColorMap();` 之后才渲染。
2. `context.terminalWidth = getTerminalWidth()`（§6.1）。`renderStatusLine` 和 terminal-width widget 在它为 `null` 时会再探测一次；结果相同，Rust 探测一次即可。
3. `preRenderAllWidgets` → `calculateMaxWidthsFromPreRendered` → 逐行 `renderStatusLine`。
4. 每行：`getVisibleText(line)`（§5.1）后做 JS `trim()`，为空则不输出、不推进全局序号。JS `trim()` 去掉 U+0009–U+000D、U+0020、U+00A0、U+1680、U+2000–U+200A、U+2028、U+2029、U+202F、U+205F、U+3000、U+FEFF；与 Rust `str::trim` 不同（Rust 多去 U+0085、少去 U+FEFF）。
5. 有配置错误时第一条输出行前加徽标：`applyColors("⚠ invalid config", "red", undefined, false, …)` + `" | "`。出错时 settings 恒为默认值（colorLevel 2），字节恒为 `\x1b[38;5;160m⚠ invalid config\x1b[39m | `（空格随后被替换）。
6. `line.replace(/ /g, " ")`：行内**所有** U+0020 都换成 NBSP，包括 OSC 8 URL、SGR 之间的空格、flex 填充、徽标。制表符、已有的 NBSP 等不变。
7. 输出 `"\x1b[0m" + line + "\n"`（`console.log`）。
8. 输出后推进三个全局序号（§10）。updatemessage 在所有行之后原样输出（见 01 §5.4）。

## 3. 颜色

### 3.1 颜色级别

```js
function getColorLevelString(level) {
  switch (level) { case 0: case 1: return "ansi16"; case 3: return "truecolor"; case 2: default: return "ansi256"; }
}
```

chalk 的 `level` 等于 `settings.colorLevel`。chalk 在 `level <= 0` 时不输出任何样式（`applyStyle` 直接返回原串）。因此 **colorLevel 0 与 1 使用同一套 ansi16 映射，但 level 0 时所有“命名颜色”都得到空序列**；`ansi256:N`、`hex:RRGGBB`、渐变不经过 chalk，level 0 仍照常输出（用例 `colors-01`）。

### 3.2 `getColorAnsiCode(colorName, colorLevel, isBackground)`

返回单个 SGR 序列或空串，按以下顺序判断：

1. `colorName` 为假值 → `""`。
2. 以 `gradient:` 开头（§4）：`parseGradientSpec` 失败 → `""`；ansi16 → `""`；ansi256 → `\x1b[38;5;{rgbToAnsi256(first)}m`（背景 `48;5`）；truecolor → `\x1b[38;2;r;g;bm`（背景 `48;2`）。`first` 是第一个色标。
3. 以 `ansi256:` 开头：`code = parseInt(rest, 10)`；`!isNaN(code) && 0 <= code <= 255` 时输出 `\x1b[38;5;{code}m` / `\x1b[48;5;{code}m`，否则 `""`。`parseInt` 是 JS 语义：跳过前导 JS 空白，可带 `+`/`-`，读到第一个非数字为止（`"12abc"` → 12，`"-0"` → `-0`，输出为 `0`），无数字为 NaN。与颜色级别无关。
4. 以 `hex:` 开头：剩余部分须匹配 `/^[0-9A-Fa-f]{6}$/`，输出 `\x1b[38;2;r;g;bm` / `\x1b[48;2;r;g;bm`（十进制），否则 `""`。与颜色级别无关。
5. 在 COLOR_MAP 中按名查找（区分大小写）。找不到 → `""`。**`gray`、`grey`、`bgGray` 不在 COLOR_MAP 中**，结果为空（普通模式 separator 的默认色就是 `"gray"`，所以默认分隔符不带颜色）。
6. 找到：chalk level 为 0 → `""`；否则按颜色级别取下表的码。

| name | ansi16 | ansi256 | truecolor |
| --- | --- | --- | --- |
| black / bgBlack | 30 / 40 | 16 | `#000000` |
| red / bgRed | 31 / 41 | 160 | `#cc0000` |
| green / bgGreen | 32 / 42 | 70 | `#4e9a06` |
| yellow / bgYellow | 33 / 43 | 178 | `#c4a000` |
| blue / bgBlue | 34 / 44 | 26 | `#3465a4` |
| magenta / bgMagenta | 35 / 45 | 96 | `#75507b` |
| cyan / bgCyan | 36 / 46 | 30 | `#06989a` |
| white / bgWhite | 37 / 47 | 188 | `#d3d7cf` |
| brightBlack / bgBrightBlack | 90 / 100 | 59 | `#555753` |
| brightRed / bgBrightRed | 91 / 101 | 203 | `#ef2929` |
| brightGreen / bgBrightGreen | 92 / 102 | 155 | `#8ae234` |
| brightYellow / bgBrightYellow | 93 / 103 | 227 | `#fce94f` |
| brightBlue / bgBrightBlue | 94 / 104 | 111 | `#729fcf` |
| brightMagenta / bgBrightMagenta | 95 / 105 | 140 | `#ad7fa8` |
| brightCyan / bgBrightCyan | 96 / 106 | 80 | `#34e2e2` |
| brightWhite / bgBrightWhite | 97 / 107 | 231 | `#eeeeec` |

序列格式：ansi16 `\x1b[{n}m`；ansi256 `\x1b[38;5;{n}m`（`bg*` 名为 `\x1b[48;5;{n}m`）；truecolor `\x1b[38;2;r;g;bm`（`bg*` 为 `48;2`）。

**前景名与背景名决定序列种类，`isBackground` 参数对命名颜色不起作用**：`getColorAnsiCode("red", lvl, true)` 返回前景序列，`getColorAnsiCode("bgRed", lvl, false)` 返回背景序列。渲染器只会把前景名用于前景、背景名用于背景（经 `bgToFg` 转换），但用户把 `backgroundColor` 写成前景名（如 `"red"`）时会在“背景”位置输出前景序列，后缀仍是 `\x1b[49m`（用例 `colors-05` 的 `i`）。

### 3.3 `bgToFg(colorName)`

```js
if (!colorName) return;                                   // undefined
if (colorName.startsWith("ansi256:") || colorName.startsWith("hex:")) return colorName;
if (colorName.startsWith("bgBright")) { const b = colorName.substring(8);
  return "bright" + b.charAt(0).toUpperCase() + b.slice(1).toLowerCase(); }
else if (colorName.startsWith("bg")) { const b = colorName.substring(2);
  return b.charAt(0).toLowerCase() + b.slice(1); }
return colorName;                                         // 包括 gradient:...
```

### 3.4 `applyColors(text, fg, bg, bold, colorLevel, dim)`（普通模式使用）

```js
const styledText = dim === "parens" ? applyParensDim(text, bold) : text;
if (!fg && !bg && !bold && dim !== true) return styledText;
let prefix = "", suffix = "";
if (bold) prefix += "\x1b[1m";
if (dim === true) prefix += "\x1b[2m";
if (bold || dim === true) suffix = "\x1b[22m" + suffix;
if (bg) { const c = getColorAnsiCode(bg, colorLevel, true); if (c) { prefix += c; suffix = "\x1b[49m" + suffix; } }
if (fg) {
  const stops = parseGradientSpec(fg);
  if (stops && colorLevel !== "ansi16")
    return prefix + applyGradientToText(styledText, stops, colorLevel) + "\x1b[39m" + suffix;
  const c = getColorAnsiCode(fg, colorLevel, false);
  if (c) { prefix += c; suffix = "\x1b[39m" + suffix; }
}
return prefix + styledText + suffix;
```

结果形如 `[1m][2m][bg][fg]文本[39m][49m][22m]`。渐变前景即使文本全是空白也会追加 `\x1b[39m`（用例 `gradient-02` 最后一行）。

### 3.5 `applyParensDim(text, bold)`

```js
const intensityReset = bold ? "\x1b[22;1m" : "\x1b[22m";
return text.replace(/\([^()]*\)/g, (span) => `\x1b[2m${span}${intensityReset}`);
```

匹配最内层、不含括号的 `(...)`，从左到右不重叠。

### 3.6 渲染器直接调用 chalk 的三处

| 调用 | level ≥ 1 | level 0 |
| --- | --- | --- |
| `source_default.reset("")` | `""`（chalk 对空串直接返回） | `""` |
| `source_default.reset(pad)`（`pad` 非空） | `"\x1b[0m" + pad + "\x1b[0m"` | `pad` |
| `source_default.gray(" \| ")` | `"\x1b[90m \| \x1b[39m"`（任何级别都是 ansi16 的 90） | `" \| "` |

`pad` 含 `\n` 时 chalk 会把每个换行替换为 `"\x1b[0m\n\x1b[0m"`（CRLF 时为 `"\x1b[0m\r\n\x1b[0m"`）。

## 4. 渐变（`src/utils/gradient.ts`）

### 4.1 解析

```js
const GRADIENT_PREFIX = "gradient:";
function parseGradientSpec(value) {
  if (!value?.startsWith(GRADIENT_PREFIX)) return null;
  const body = value.slice(9).trim();                    // JS trim
  if (!body) return null;
  const preset = GRADIENT_PRESETS[body.toLowerCase()];
  const rawStops = preset ?? body.split(body.includes(",") ? "," : "-");
  const stops = rawStops.map(s => s.trim()).filter(s => s.length > 0).map(resolveStopToRgb).filter(x => x !== null);
  return stops.length >= 2 ? stops : null;
}
// resolveStopToRgb: 去掉前缀 "hex:" 或 "#" 后须匹配 /^[0-9A-Fa-f]{6}$/，否则 null
```

`toLowerCase` 用于预设名查找（`"gradient: RETRO "` 命中 retro）。预设：

| 名称 | 色标 |
| --- | --- |
| atlas | `#feac5e #c779d0 #4bc0c8` |
| cristal | `#bdfff3 #4ac29a` |
| teen | `#77a1d3 #79cbca #e684ae` |
| mind | `#473b7b #3584a7 #30d2be` |
| morning | `#ff5f6d #ffc371` |
| vice | `#5ee7df #b490ca` |
| passion | `#f43b47 #453a94` |
| fruit | `#ff4e50 #f9d423` |
| instagram | `#833ab4 #fd1d1d #fcb045` |
| retro | `#3f51b1 #5a55ae #7b5fac #8f6aae #a86aa4 #cc6b8e #f18271 #f3a469 #f7c978` |
| summer | `#fdbb2d #22c1c3` |
| rainbow | `#ff0000 #ffff00 #00ff00 #00ffff #0000ff #ff00ff #ff0000` |
| pastel | `#aee9d8 #cdeeb0 #f6f0a8 #f7c8a8 #f3aecb #c3b6f0 #aee9d8` |

`isGradientSpec(v)` 只看前缀 `gradient:`，与能否解析无关。

### 4.2 取色（OKLab 插值）

```js
function srgbToLinear(c) { const n = c / 255; return n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4; }
function linearToSrgb(c) { const v = c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;
  return Math.round(Math.min(1, Math.max(0, v)) * 255); }
function rgbToOklab({r,g,b}) {
  const lr = srgbToLinear(r), lg = srgbToLinear(g), lb = srgbToLinear(b);
  const l = 0.4122214708*lr + 0.5363325363*lg + 0.0514459929*lb;
  const m = 0.2119034982*lr + 0.6806995451*lg + 0.1073969566*lb;
  const s = 0.0883024619*lr + 0.2817188376*lg + 0.6299787005*lb;
  const L = Math.cbrt(l), M = Math.cbrt(m), S = Math.cbrt(s);
  return { L: 0.2104542553*L + 0.793617785*M - 0.0040720468*S,
           a: 1.9779984951*L - 2.428592205*M + 0.4505937099*S,
           b: 0.0259040371*L + 0.7827717662*M - 0.808675766*S };
}
function oklabToRgb(lab) {
  const l_ = lab.L + 0.3963377774*lab.a + 0.2158037573*lab.b;
  const m_ = lab.L - 0.1055613458*lab.a - 0.0638541728*lab.b;
  const s_ = lab.L - 0.0894841775*lab.a - 1.291485548*lab.b;
  const l = l_**3, m = m_**3, s = s_**3;
  return { r: linearToSrgb( 4.0767416621*l - 3.3077115913*m + 0.2309699292*s),
           g: linearToSrgb(-1.2684380046*l + 2.6097574011*m - 0.3413193965*s),
           b: linearToSrgb(-0.0041960863*l - 0.7034186147*m + 1.707614701*s) };
}
function sampleGradient(stops, t) {
  const clamped = Math.min(1, Math.max(0, t));
  const scaled = clamped * (stops.length - 1);
  const i = Math.min(stops.length - 2, Math.floor(scaled));
  const f = scaled - i;
  const A = rgbToOklab(stops[i]), B = rgbToOklab(stops[i + 1]);
  return oklabToRgb({ L: A.L + (B.L - A.L)*f, a: A.a + (B.a - A.a)*f, b: A.b + (B.b - A.b)*f });
}
function rgbToAnsi256({r,g,b}) {
  if (r === g && g === b) { if (r < 8) return 16; if (r > 248) return 231; return Math.round((r - 8) / 247 * 24) + 232; }
  return 16 + 36*Math.round(r/255*5) + 6*Math.round(g/255*5) + Math.round(b/255*5);
}
function gradientCodeAt(stops, t, level) {
  const c = sampleGradient(stops, t);
  return level === "truecolor" ? `\x1b[38;2;${c.r};${c.g};${c.b}m` : `\x1b[38;5;${rgbToAnsi256(c)}m`;
}
```

- 每次取色都重新把两端色标转 OKLab（色标本身不缓存，结果与缓存无差别）。
- 端点处 `t=0`/`t=1` 的结果是色标经 OKLab 往返后的值，可能与原色差 1（实测 `#feac5e` → `254;172;94`）。
- `Math.round` 是“.5 向 +∞”；这里的参数都非负，与 Rust `f64::round` 相同。`**` 对应 `powf`，`Math.cbrt` 对应 `cbrt`。

### 4.3 `applyGradientToText(text, stops, level)`（widget 前景渐变）

- `level === "ansi16"` 或文本为空 → 原样返回。
- 第一遍：跳过转义序列（§5.1 的规则，用 gradient.ts 自带的同款解析器），统计非空白**码点**数 `visibleCount`（JS `\s`：U+0009–U+000D、U+0020、U+00A0、U+1680、U+2000–U+200A、U+2028、U+2029、U+202F、U+205F、U+3000、U+FEFF）。为 0 → 原样返回。
- 第二遍：转义序列原样输出；空白码点原样输出；第 `index` 个非空白码点前插入 `gradientCodeAt(stops, index / max(1, visibleCount - 1), level)`。
- 按码点而非显示簇着色：组合字符、ZWJ 序列中的每个码点都各自带一个颜色序列。

### 4.4 整行渐变 `applyLineGradientSegment(text, stops, level, startColumn, totalWidth)`

```js
const visibleWidth = getVisibleWidth(text);
if (stops.length === 0 || level === "ansi16" || totalWidth <= 1) return { text, nextColumn: startColumn + visibleWidth };
const denominator = totalWidth - 1;
let out = "", column = startColumn, i = 0;
while (i < text.length) {
  const esc = parseEscapeSequence(text, i);
  if (esc) { out += esc.sequence; i = esc.nextIndex; continue; }
  const cluster = consumeDisplayCluster(text, i);
  out += gradientCodeAt(stops, column / denominator, level) + cluster.text;
  column += getClusterWidth(cluster.text);
  i = cluster.nextIndex;
}
return { text: out, nextColumn: column };
```

按显示簇着色，空白也着色，零宽簇也插入颜色序列。`applyLineGradient(text, stops, level)` = 以 `totalWidth = getVisibleWidth(text)`、`startColumn = 0` 调用上式；结果与原文相同时原样返回，否则追加 `\x1b[39m`。

## 5. ANSI 解析、显示宽度与截断（`src/utils/ansi.ts`）

### 5.1 转义序列识别 `parseEscapeSequence(input, i)`

| 起始 | 规则 |
| --- | --- |
| `ESC [` | CSI：从 `i+2` 起找第一个码元在 0x40–0x7E 的字符（含 `[`、`@`、字母、`~` 等），序列到它为止；找不到则吞到串尾 |
| `ESC ]` | OSC：从 `i+2` 起找 BEL（0x07）、ST（U+009C）或 `ESC \`；序列含结束符；找不到吞到串尾 |
| `ESC` + 其他任意一个码元 | 两码元序列 |
| 串尾的单独 `ESC` | 单个 `ESC` |
| U+009B | C1 CSI，同 CSI，从 `i+1` 起 |
| U+009D | C1 OSC，同 OSC，从 `i+1` 起 |

OSC 额外记录：体（不含引导和结束符）以 `8;` 开头且之后还有 `;` 时为 OSC 8；第二个 `;` 之后的 URL 非空为 `open`，为空为 `close`；结束符为 BEL 记为 `bel`，否则 `st`。

注意“ESC + 其他码元”按 UTF-16 码元取：ESC 后跟一个辅助平面字符时只吞掉高代理，低代理剩下。Rust 按码点处理时，此情形下应把整个码点视为序列的一部分还是可见字符会产生差异；正常输入不会出现，本文不作要求。

- `getVisibleText(text)`：删除所有转义序列后的文本。
- `stripSgrCodes(text)`：`text.replace(/\x1b\[[0-9;]*m/g, "")`。
- `getVisibleWidth(text) = getTextDisplayWidth(getVisibleText(text))`。

### 5.2 显示簇 `consumeDisplayCluster(text, start)`

```text
first = text[start] 的码点
若 first 是区域指示符（U+1F1E6–U+1F1FF）：若下一个码点也是，则两者成簇；返回
否则循环看下一个码点 c：
  c 是变体选择符（U+FE00–U+FE0F、U+E0100–U+E01EF）、U+20E3、\p{Mark}、\p{Emoji_Modifier} → 并入，继续
  c 是 ZWJ（U+200D）→ 并入 ZWJ，再无条件并入其后一个码点（若有），继续
  否则结束
```

### 5.3 簇宽 `getClusterWidth(cluster)`

1. 空串，或簇内每个码点都属于 {ZWJ、U+20E3、变体选择符、`\p{Mark}`、`\p{Emoji_Modifier}`} → 0。
2. “文本样式象形符”规则：`stringWidth(cluster) > 1`，且簇内**没有**任何 ZWJ、U+20E3、变体选择符、区域指示符、`\p{Emoji_Presentation}`、`\p{Emoji_Modifier}`，且**有**至少一个 `\p{Extended_Pictographic}` → 1。例：`☺`（U+263A）、`✔`（U+2714）、`©` 宽 1；`☺️`（带 FE0F）宽 2。
3. 否则 `stringWidth(cluster)`。

`getTextDisplayWidth(text)` = 逐簇求和。

### 5.4 `stringWidth(s)`（string-width 7.x，`ambiguousIsNarrow = true`）

1. 空串为 0；先用 ansi-regex 去掉 ANSI（输入已是可见文本，实际不起作用）。
2. 用 `new Intl.Segmenter()`（默认 grapheme 粒度）切成扩展字形簇；对每个字形簇取**第一个码点** `c`：
   - `c <= 0x1F` 或 `0x7F <= c <= 0x9F` → 0
   - `0x200B <= c <= 0x200F` 或 `c == 0xFEFF` → 0
   - `c` 在 0x300–0x36F、0x1AB0–0x1AFF、0x1DC0–0x1DFF、0x20D0–0x20FF、0xFE20–0xFE2F → 0
   - `c` 是代理码元 → 0；`0xFE00 <= c <= 0xFE0F` → 0
   - 整个字形簇恰好是一个 `\p{Default_Ignorable_Code_Point}` 码点 → 0
   - emoji-regex 在字形簇内**任意位置**匹配成功 → 2
   - 否则 `eastAsianWidth(c)`：落在 fullwidth 或 wide 表中为 2，否则 1（ambiguous 按窄处理）。
3. 求和。

数据来源（全部取自原版 bundle，Rust 应在开发期用 node 生成静态表并提交，运行时只做二分查找）：

| 数据 | bundle 位置 | 规模 |
| --- | --- | --- |
| `fullwidthRanges` | 第 13347 行 | 3 段 |
| `wideRanges` | 第 13350 行 | 闭区间对数组 |
| emoji-regex | 第 13443 行 | 见下 |
| `\p{Mark}` 等 Unicode 属性 | node 24.19 / ICU 78.3 / Unicode 17.0 的正则属性 | Mark 2543 码点 327 段；Emoji_Modifier 5；Emoji_Presentation 1219 码点 81 段；Extended_Pictographic 2848 码点 156 段；Default_Ignorable_Code_Point 4174 码点 17 段 |

emoji-regex 的等价判定（已用 node 对全部单码点、全部 keycap、全部区域指示符对、20 万个随机串验证零差异）：字形簇匹配，当且仅当满足任一：

- 含有一个“单码点即匹配”的码点（集合 S1：1400 个码点，147 段；用 node 对 0..=0x10FFFF 逐个 `re.test(String.fromCodePoint(cp))` 生成）；
- 含有 keycap 序列 `[#*0-9] U+FE0F? U+20E3`；
- 含有一对相邻区域指示符且该对在 emoji-regex 的旗帜列表中（259 对，用 node 穷举 26×26 生成）。

字形簇切分必须遵循 UAX #29 扩展字形簇规则（不只是 ZWJ）：例如簇 `U+200B U+0903` 会被 Segmenter 拆成两个字形簇（U+200B 是 Control），宽度为 0+1；`CR`/`LF`/Control 后的 Extend 也会单独成簇。Rust 可用 `unicode-segmentation` 的 extended graphemes（其 Unicode 版本与 node 的 17.0 可能不同，仅影响新码点）。

### 5.5 `truncateStyledText(text, maxWidth, { ellipsis })`

```js
if (maxWidth <= 0) return "";
if (getVisibleWidth(text) <= maxWidth) return text;
const ellipsis = (options.ellipsis ?? true) ? "..." : "";
if (ellipsis && maxWidth <= 3) return ".".repeat(maxWidth);   // 不保留任何转义序列
const target = Math.max(0, maxWidth - ellipsis.length);
let out = "", width = 0, i = 0, truncated = false, openOsc8 = null;
while (i < text.length) {
  const esc = parseEscapeSequence(text, i);
  if (esc) { out += esc.sequence; i = esc.nextIndex;
    if (esc.osc8Action === "open") openOsc8 = esc.osc8Terminator ?? "st";
    else if (esc.osc8Action === "close") openOsc8 = null;
    continue; }
  // 从 i 起取到下一个转义序列之前的可见片段，只在片段内取第一个显示簇
  const cluster = consumeDisplayCluster(visibleSegment, 0);
  const w = getClusterWidth(cluster.text);
  if (width + w > target) { truncated = true; break; }
  out += cluster.text; width += w; i += cluster.text.length;
}
if (!truncated) return text;
if (openOsc8) out += openOsc8 === "bel" ? "\x1b]8;;\x07" : "\x1b]8;;\x1b\\";
return out + ellipsis;
```

- 截断点之前的所有转义序列（包括紧跟在最后一个保留簇之后、截断簇之前的序列）都保留；截断点之后的全部丢弃，**不补 `\x1b[39m`/`\x1b[49m`/`\x1b[0m`**（用例 `truncate-*`、`powerline-08`）。
- 簇不跨越转义序列：簇在下一个转义序列前截止。
- 打开的 OSC 8 链接在截断后补关闭序列，结束符与打开时一致。

## 6. 终端宽度

### 6.1 探测 `getTerminalWidth()`

1. `CCSTATUSLINE_WIDTH` 非空且 `parseInt(v, 10)` 为正整数 → 返回（`"45px"` → 45；`"0"`、`"abc"` 继续）。
2. Windows 返回 null（不在范围内）。
3. `pid = process.pid`，最多 8 次：
   - 父 pid：`/bin/sh -c "ps -o ppid= -p <pid>"`，`trim` 后 `parseInt`，非正整数或命令失败 → 结束循环。
   - `pid = 父 pid`；`ps -o tty= -p <pid>` 去掉全部空白，为空、`?`、`??` 或命令失败 → 继续下一层。
   - 依次执行 `stty -F /dev/<tty> size 2>/dev/null | awk '{print $2}'`、`stty -f ...`、`stty size < /dev/<tty> 2>/dev/null | awk ...`（均经 `/bin/sh`），第一个 `parseInt` 为正整数的输出即结果（返回）。都不是 → 继续下一层。
   - 注意第一个检查的是**父进程**，不是自身。
4. `tput cols 2>/dev/null`（`execSync` 默认 shell，stdin 管道、stderr 忽略），`parseInt` 为正整数则返回。
5. null。

所有子进程无超时、继承环境。

Rust 等价实现（无需子进程）：

- 父 pid：`/proc/<pid>/stat` 第 4 字段（注意 comm 字段可能含空格和括号，取最后一个 `)` 之后再分割）。为 0 或读取失败即结束。
- 控制终端：同文件第 7 字段 `tty_nr`；0 表示无终端（ps 显示 `?`）。设备号 `major = (tty_nr >> 8) & 0xfff`，`minor = (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00)`。major 136–143 为 `/dev/pts/{(major-136)*256+minor}`；其他设备按 ps 的做法在 `/dev` 下找同设备号的字符设备（`tty1`、`ttyS0`、`console` 等）。
- 宽度：`open(path, O_RDONLY|O_NONBLOCK)` 后 `ioctl(TIOCGWINSZ)`，`ws_col > 0` 即结果；打开失败（权限）、非终端或 `ws_col == 0` 都视为本层失败，继续上一层（三条 stty 命令在 Linux 上结果相同：`-f` 是无效参数，输出为空）。
- 第 4 步较少走到，可直接 `sh -c "tput cols 2>/dev/null"` 保持与 ncurses 一致（ncurses 在无终端时用 `COLUMNS`，再退回 terminfo 的 `cols`，例如 `TERM=xterm` 无 `COLUMNS` 时为 80；`TERM` 未设置时失败）。

### 6.2 有效宽度 `resolveEffectiveTerminalWidth(detectedWidth, settings, context)`

```js
if (!detectedWidth) return null;
if (flexMode === "full") return detectedWidth - 6;
if (flexMode === "full-minus-40") return detectedWidth - 40;
if (flexMode === "full-until-compact")
  return calculateContextPercentage(context) >= settings.compactThreshold ? detectedWidth - 40 : detectedWidth - 6;
return null;
```

（`isPreview` 分支只用于 TUI。）结果可以是 0 或负数，下游都按 JS 真值/`> 0` 判断，见 §8.4、§9.6。

`calculateContextPercentage(context)`：stdin `context_window` 给出 `used_percentage` 时用它（夹到 0–100）；否则由 `current_usage`/`context_window_size` 计算；再否则由 transcript 的 `tokenMetrics.contextLength / maxTokens * 100`（上限 100）；都没有时为 0。细节见 `04-context-tokens.md` 的 `getContextWindowMetrics` 与 `getContextConfig`。

## 7. 预渲染与 autoAlign 列宽

### 7.1 `preRenderAllWidgets(lines, settings, context)`

对每行每个 item 生成 `{ content, plainLength, widget }`：

- `separator`、`flex-separator`、未知类型 → `content = ""`。
- 其他：`content = widget.render(context.minimalist ? { ...item, rawValue: true } : item, context, settings) ?? ""`；`plainLength = getVisibleWidth(content)`。

`render` 抛出的异常不会被捕获（会让整个进程走 “Error parsing JSON” 分支退出 1，见 01）。所有行都预渲染，包括之后被跳过的空行。

### 7.2 `calculateMaxWidthsFromPreRendered(preRenderedLines, settings)`

```js
const { leading, trailing } = resolvePaddingSides(settings.defaultPadding ?? "", settings.defaultPaddingSide);
const paddingPairLength = leading.length + trailing.length;      // UTF-16 码元数，不是显示宽度
for (const line of preRenderedLines) {
  const isBoundary = e => e?.widget.type === "separator" || e?.widget.type === "flex-separator";
  const hasNextRendered = idx => { for (j = idx+1..) { if (isBoundary(line[j])) return false; if (line[j].content) return true; } return false; };
  const rendered = line.map((e, idx) => ({ ...e, mergesWithNext: Boolean(e.widget.merge && hasNextRendered(idx)) }))
                       .filter(e => !isBoundary(e) && e.content);
  let pos = 0;
  for (let i = 0; i < rendered.length; i++) {
    if (rendered[i].widget.excludeFromAutoAlign) break;
    let total = rendered[i].plainLength + paddingPairLength, j = i;
    while (j < rendered.length - 1 && rendered[j].mergesWithNext) {
      j++;
      total += rendered[j - 1].widget.merge === "no-padding" ? rendered[j].plainLength
                                                             : rendered[j].plainLength + paddingPairLength;
    }
    maxWidths[pos] = Math.max(maxWidths[pos] ?? total, total);
    i = j; pos++;
  }
}
```

`resolvePaddingSides(p, side)`：`left` → `{p, ""}`；`right` → `{"", p}`；其他（含缺省）→ `{p, p}`。

始终计算，但只有 powerline + autoAlign 使用。

## 8. 普通模式 `renderStatusLine`（`powerline.enabled` 为假）

记 `colorLevel = getColorLevelString(settings.colorLevel)`，`detected = context.terminalWidth`，`tw = resolveEffectiveTerminalWidth(detected, …)`。

### 8.1 `applyColorsWithOverride(text, fg, bg, bold, dim)`

```js
let fgColor = fg;
const o = settings.overrideForegroundColor;
if (o && o !== "none") {
  if (!isGradientSpec(o)) fgColor = o;
  else if (colorLevel !== "ansi16") fgColor = undefined;     // 由整行渐变着色（§8.5）
}
let bgColor = bg;
if (settings.overrideBackgroundColor && settings.overrideBackgroundColor !== "none") bgColor = settings.overrideBackgroundColor;
return applyColors(text, fgColor, bgColor, settings.globalBold || bold, colorLevel, dim);
```

无效渐变（如 `gradient:ff0000`）在 ansi256/truecolor 下同样清空前景，且 §8.5 不会着色，整行无前景色（用例 `gradient-10`）。

### 8.2 元素列表

遍历 item（下标 `i`）：

- **separator**：向前跳过 separator/flex-separator，找到第一个普通 item；它的预渲染内容非空才保留本分隔符（没有前驱或前驱为空 → 丢弃）。
  - 字符 `sepChar = item.character ?? settings.defaultSeparator ?? "|"`，`formatSeparator`：`"|"` → `" | "`，`" "` → `" "`，`","` → `", "`，`"-"` → `" - "`，其他原样。
  - 颜色：`color = item.color ?? "gray"`（gray 无序列），`bg = item.backgroundColor`，`bold = item.bold`，`dim = item.dim`。
  - `inheritSeparatorColors` 为真、`i > 0`、且 `!item.color && !item.backgroundColor` 时：若 `lines[i-1]`（紧邻的前一个 item）不是 separator/flex-separator，则 `color = prev.color || getDefaultColor(prev)`（未知类型为 `"white"`），`bg = prev.backgroundColor`，`bold = prev.bold`，`dim = prev.dim`。
  - 内容 `applyColorsWithOverride(formatted, color, bg, bold, dim)`，类型 `separator`。
- **flex-separator**：内容字面量 `"FLEX"`，类型 `flex-separator`，置 `hasFlex = true`。
- **其他**：预渲染内容为空则跳过。
  - `custom-command` 且 `preserveColors`：`maxWidth > 0` 且显示宽度超出时 `truncateStyledText(text, maxWidth, { ellipsis: false })`；不套任何颜色（也不受 override、globalBold 影响）。
  - 否则 `applyColorsWithOverride(text, item.color ?? getDefaultColor(), item.backgroundColor, item.bold, item.dim)`。

列表为空 → 返回 `""`。然后从尾部弹出所有类型为 `separator` 的元素（flex 不弹）。

### 8.3 拼接（自动分隔符与 padding）

```js
const padding = settings.defaultPadding ?? "";
const { leading, trailing } = resolvePaddingSides(padding, settings.defaultPaddingSide);
const defaultSep = settings.defaultSeparator ? formatSeparator(settings.defaultSeparator) : "";
const hasColorOverride = (bgOverride 有效) || (fgOverride 有效);   // 有效 = 真值且不是 "none"
elements.forEach((elem, index) => {
  const prev = elements[index - 1];
  if (defaultSep && index > 0 && elem.type !== "flex-separator" && prev.type !== "flex-separator" && !prev.widget.merge) {
    if (settings.inheritSeparatorColors) {
      let c = prev.widget.color;
      if (!c && prev.widget.type !== "separator" && prev.widget.type !== "flex-separator") c = getDefaultColor(prev.widget) ?? "white";
      push(applyColorsWithOverride(defaultSep, c, prev.widget.backgroundColor, prev.widget.bold, prev.widget.dim));
    } else if (hasColorOverride) push(applyColorsWithOverride(defaultSep, undefined, undefined));
    else push(defaultSep);
  }
  if (elem.type === "separator" || elem.type === "flex-separator") { push(elem.content); return; }
  const next = elements[index + 1];
  const omitLead = prev?.widget.merge === "no-padding";
  const omitTrail = elem.widget.merge === "no-padding" && next && next.type !== "separator" && next.type !== "flex-separator";
  if (padding && (elem.widget.backgroundColor || hasColorOverride)) {
    const l = omitLead || !leading ? "" : applyColorsWithOverride(leading, undefined, elem.widget.backgroundColor);
    const t = omitTrail || !trailing ? "" : applyColorsWithOverride(trailing, undefined, elem.widget.backgroundColor);
    push(l + elem.content + t);
  } else if (padding) {
    const l = omitLead || !leading ? "" : chalk.reset(leading);
    const t = omitTrail || !trailing ? "" : chalk.reset(trailing);
    push(l + elem.content + t);
  } else push(elem.content);
});
```

要点：

- 自动分隔符也会插在 separator 元素前后（同时有 `defaultSeparator` 和 separator widget 时会出现连续分隔符，用例 `separator-02`）。
- “前一个元素 merge”只看 `prev.widget.merge` 的真值，不检查后面是否有内容；前一个元素是 separator 时看的是 separator item 的 `merge`。
- `omitLead` 只看前一个元素是否 `no-padding`（不论前一个是什么类型）；`omitTrail` 要求后一个元素存在且不是 separator/flex。
- 有背景或有任一覆盖色时 padding 用 `applyColorsWithOverride(pad, undefined, widgetBg)`：fg 覆盖（非渐变）会给 padding 加前景序列，bg 覆盖替换背景；在 colorLevel 0 下命名色为空序列，padding 原样。
- `custom-command` + `preserveColors` 元素同样参与 padding 逻辑（它的 `widget.backgroundColor` 仍决定 padding 背景）。

### 8.4 flex 与截断

```js
if (hasFlex && tw) {                                     // tw 为真值：非 null 且非 0（负数也算真）
  按 finalElements 中等于字符串 "FLEX" 的元素切分成 parts；
  const total = sum(getVisibleWidth(part.join("")));
  const flexCount = parts.length - 1;
  const space = Math.max(0, tw - total);
  const per = Math.floor(space / flexCount), extra = space % flexCount;
  拼接：part0 + " ".repeat(per + (0 < extra ? 1 : 0)) + part1 + " ".repeat(per + (1 < extra ? 1 : 0)) + ...;
} else if (hasFlex && !tw) {
  每个 "FLEX" 替换为 chalk.gray(" | ")，其余原样拼接；
} else 直接拼接;
const maxWidth = tw ?? detected;                         // tw 为 0 时仍是 0
if (maxWidth && maxWidth > 0 && getVisibleWidth(line) > maxWidth) line = truncateStyledText(line, maxWidth, { ellipsis: true });
line = maybeApplyForegroundGradient(line);               // §8.5
```

- 切分按**元素值**比较：任何最终内容恰好是 `"FLEX"` 的元素都会被当作 flex 位置，例如 colorLevel 0 下无样式的 custom-text `FLEX`（用例 `flex-12`）。只有 `hasFlex` 为真（存在 flex-separator）时才切分。
- `tw` 为负（如 full-minus-40 且宽度 < 40）：flex 宽度为 0，且不截断（用例 `flex-03`）。
- `tw` 为 0（如 full 且宽度 6）：走 `!tw` 分支显示灰色 ` | `，不截断（用例 `flex-11`）。
- 宽度探测失败（`detected` 为 null）：同上（用例 `flex-08`）。

### 8.5 整行前景渐变 `maybeApplyForegroundGradient`

`stops = parseGradientSpec(settings.overrideForegroundColor)`；有效时 `applyLineGradient(line, stops, colorLevel)`（§4.4），否则原样。它在截断之后执行，省略号也参与着色（用例 `gradient-07`）。整行所有可见簇（含分隔符、padding、flex 空格）按列着色；ansi16 时不变。

## 9. powerline 模式 `renderPowerlineStatusLine`

参数：`globalSeparatorOffset = context.globalSeparatorIndex`，`globalThemeColorOffset = context.globalPowerlineThemeIndex`，`startCapIndex = context.globalPowerlineStartCapIndex`（主流程总会提供）。

### 9.1 准备

```js
const separators = config.separators ?? [""];
const invertBgs = config.separatorInvertBackground ?? separators.map(() => false);
const getStartCap = k => startCaps.length > 0 ? startCaps[(startCapIndex + k) % startCaps.length] ?? "" : "";
const getEndCap   = k => endCaps.length   > 0 ? endCaps[(startCapIndex + k) % endCaps.length]   ?? "" : "";
// 主题：theme 存在且不是 "custom" 且在 POWERLINE_THEMES 中 → themeColors = theme[ansi16 ? 1 : ansi256 ? 2 : 3]
const gradStops = parseGradientSpec(settings.overrideForegroundColor);
```

`separators[k] ?? ""` 的回退只在数组有空洞时生效，JSON 配置不会出现。overrideBackgroundColor 在 powerline 中**完全不使用**。

过滤掉 separator 与 flex-separator 后为空 → 返回 `""`。separator widget 在 powerline 中不输出，只作为 merge 的边界；flex-separator 生成占位。

### 9.2 widget 元素

对每个非 separator/flex 的 item（原下标 `oi`），预渲染内容为空则跳过；否则：

```js
const { leading, trailing } = resolvePaddingSides(settings.defaultPadding ?? "", settings.defaultPaddingSide);
if (fgOverride 有效 && type === "custom-command" && item.preserveColors) text = stripSgrCodes(text);
// mergesWithNext(oi)：item.merge 为真，且 oi 之后、遇到 separator/flex-separator 之前存在内容非空的 item
// prev(oi)：oi 之前、遇到 separator/flex-separator 之前最近的内容非空 item 的下标，或 null
const omitLead  = items[prev]?.merge === "no-padding" && mergesWithNext(prev);
const omitTrail = item.merge === "no-padding" && mergesWithNext(oi);
content = (omitLead ? "" : leading) + text + (omitTrail ? "" : trailing);
let fg = item.color ?? getDefaultColor(), bg = item.backgroundColor;
if (themeColors) {
  if (!(type === "custom-command" && item.preserveColors)) fg = themeColors.fg[idx % fg.length] ?? fg;
  bg = themeColors.bg[idx % bg.length] ?? bg;
  if (!mergesWithNext(oi)) idx++;
}
if (fgOverride 有效 && !isGradientSpec(fgOverride)) fg = fgOverride;
```

`idx` 初值：`continueThemeAcrossLines ? globalThemeColorOffset : 0`。被合并的 widget 与下一个共用同一主题色。

没有任何元素 → 返回 `""`。

### 9.3 段与 flex 占位

```js
// 以 widgetElements 中的序号 r 记录：
//   flexAfter[r]：r 之后紧跟的 flex-separator 数
//   startCapBefore[r]：段号（第一个元素为 0；之后每个“前面出现过 flex 的元素”段号 +1）
//   segmentOf[r]：元素所在段号
// 行首（第一个渲染元素之前）的 flex-separator 计入 leadingFlex，不开新段
```

遍历原 item（跳过 separator）：flex-separator → `totalFlex++`；若还没有渲染元素则 `leadingFlex++`，否则 `pendingFlex++` 并给上一个渲染元素的 `flexAfter` +1。渲染元素：第一个 → `startCapBefore = segment(0)`；之后若 `pendingFlex > 0` → `segment++`、`startCapBefore = segment`；清零 `pendingFlex`；记录 `segmentOf`。

### 9.4 autoAlign

`config.autoAlign` 为真时：

```js
let pos = 0;
for (let i = 0; i < els.length; i++) {
  if (els[i].widget.excludeFromAutoAlign) break;
  if (i > 0 && els[i - 1].mergesWithNext) continue;          // 合并组的非首元素
  const maxW = maxWidths[pos];
  if (maxW !== undefined) {
    let w = getVisibleWidth(els[i].content), j = i;
    while (j < els.length - 1 && els[j].mergesWithNext) { j++; w += getVisibleWidth(els[j].content); }
    if (maxW - w > 0) els[j].content += " ".repeat(maxW - w);   // 补在合并组最后一个元素
    i = j;
  }
  pos++;
}
```

补的空格属于元素内容，随后获得该元素的背景色、参与 `applyParensDim` 和渐变。

### 9.5 逐元素输出

```js
const gradWidth = gradStops && colorLevel !== "ansi16"
  ? sum(getVisibleWidth(e.content) for e not (custom-command && preserveColors)) : 0;
let gradColumn = 0, out = FLEX.repeat(leadingFlex), sepLocal = 0;   // FLEX = "\x01FLEX_SEP\x01"
for (i, el of els) {
  const next = els[i + 1];
  const bold = settings.globalBold || el.widget.bold;
  const dim = el.widget.dim === true;
  const preserve = el.widget.type === "custom-command" && el.widget.preserveColors;
  const needsSep = i < els.length - 1 && separators.length > 0 && next && !el.mergesWithNext;
  const flexAfter = flexAfter[i] ?? 0, seg = segmentOf[i] ?? 0, isLast = i === els.length - 1;
  const endCapAfter = Boolean(getEndCap(seg)) && (flexAfter > 0 || isLast);
  if (startCapBefore[i] !== undefined) {
    const cap = getStartCap(startCapBefore[i]);
    if (cap) out += el.bg ? getColorAnsiCode(bgToFg(el.bg), lvl, false) + cap + "\x1b[39m" : cap;
  }
  let s = "";
  if (bold && !preserve) s += "\x1b[1m";
  if (dim && !preserve) s += "\x1b[2m";
  const textGrad = !preserve && gradWidth > 1 ? gradStops : null;
  const styled = el.widget.dim === "parens" && !preserve ? applyParensDim(el.content, bold) : el.content;
  if (el.fg && !preserve && !textGrad) s += getColorAnsiCode(el.fg, lvl, false);
  if (el.bg) s += getColorAnsiCode(el.bg, lvl, true);
  if (textGrad) { const r = applyLineGradientSegment(styled, textGrad, lvl, gradColumn, gradWidth); s += r.text; gradColumn = r.nextColumn; }
  else s += styled;
  if (preserve) s += "\x1b[0m";
  else {
    s += "\x1b[49m\x1b[39m";
    if (dim && bold && (needsSep || endCapAfter)) s += "\x1b[22;1m";
    else if (dim || (bold && !needsSep && !endCapAfter)) s += "\x1b[22m";
  }
  out += s;
  if (flexAfter > 0) {
    const cap = getEndCap(seg);
    if (cap) out += el.bg ? getColorAnsiCode(bgToFg(el.bg), lvl, false) + cap + "\x1b[39m" : cap;
    if (bold) out += "\x1b[22m";
    out += FLEX.repeat(flexAfter);
    continue;
  }
  if (needsSep) {
    const k = (globalSeparatorOffset + sepLocal) % separators.length;
    const sep = separators[k] ?? "", invert = invertBgs[k] ?? false;
    out += separatorOutput(el, next, sep, invert);     // 见下表
    if (bold || dim) out += "\x1b[22m";
    sepLocal++;
  }
}
// 行尾端帽
const last = els.at(-1), cap = getEndCap(segmentOf[last] ?? 0);
if (cap && !(flexAfter[last] > 0)) {
  out += last.bg ? getColorAnsiCode(bgToFg(last.bg), lvl, false) + cap + "\x1b[39m" : cap;
  if (settings.globalBold || last.widget.bold || last.widget.dim === true) out += "\x1b[22m";
}
```

要点：

- 元素内容的输出顺序固定为 `[1m][2m][fg][bg]内容[49m][39m]`，与普通模式（bg 在 fg 前）不同。`el.fg` 为空串或解析为空序列时不输出。
- `preserve` 元素不输出 bold/dim/前景，但输出背景序列，结尾用 `\x1b[0m`；它的 `bold` 仍会触发分隔符后的 `\x1b[22m`（用例 `powerline-12`）。
- `gradWidth > 1` 时前景由渐变按跨元素连续的列号着色（分隔符、端帽、preserve 元素不计列、不着色）；`gradWidth <= 1` 时退回输出 `el.fg`（用例 `gradient-09` 第二行）。widget 自身 color 为渐变时，`getColorAnsiCode` 取第一个色标（用例 `gradient-12`）。

分隔符着色 `separatorOutput(el, next, sep, invert)`，`same = el.bg && next.bg && el.bg === next.bg`，`F(x)` 表示 `getColorAnsiCode(x, lvl, false)`，`B(x)` 表示 `getColorAnsiCode(x, lvl, true)`：

| 情形 | invert = false | invert = true |
| --- | --- | --- |
| 两侧都有 bg，且相同 | `F(el.fg) + B(next.bg) + sep + "\x1b[39m\x1b[49m"` | `F(next.fg) + B(el.bg) + sep + "\x1b[39m\x1b[49m"` |
| 两侧都有 bg，不同 | `F(bgToFg(el.bg)) + B(next.bg) + sep + "\x1b[39m\x1b[49m"` | `F(bgToFg(next.bg)) + B(el.bg) + sep + "\x1b[39m\x1b[49m"` |
| 只有左侧 bg | `F(bgToFg(el.bg)) + sep + "\x1b[39m"` | 同左 |
| 只有右侧 bg | `F(bgToFg(next.bg)) + sep + "\x1b[39m"` | 同左 |
| 都没有 | `sep` | `sep` |

`F(...)` 为空序列时 `"\x1b[39m"` 等后缀仍照常输出（用例 `theme-11`）。

### 9.6 flex 展开与截断

```js
if (totalFlex > 0) {
  if (tw && tw > 0) {
    const parts = out.split(FLEX);
    const total = sum(getVisibleWidth(p));
    const n = parts.length - 1, space = Math.max(0, tw - total);
    const per = Math.floor(space / n), extra = space % n;
    out = parts[0] + Σ_{k=1..n} (" ".repeat(per + (k - 1 < extra ? 1 : 0)) + parts[k]);
  } else out = out.split(FLEX).join(" ");                  // 无宽度、0 或负数：每个 flex 一个空格
}
out += chalk.reset("");                                    // 恒为 ""
if (tw && tw > 0 && getVisibleWidth(out) > tw) out = truncateStyledText(out, tw, { ellipsis: true });
```

与普通模式不同：负的有效宽度在这里不展开 flex（每个一个空格）；只用有效宽度 `tw` 截断，`tw` 为 null 时不截断。widget 文本中若含 `"\x01FLEX_SEP\x01"` 也会被当作 flex 位置。

## 10. 跨行全局序号

主流程在**输出了**某一行之后推进（空行、trim 后为空的行都不推进）。三个计数都基于预渲染内容：

- `countSeparatorSlots(items, pre)`（所有模式都算，只有 powerline 使用）：

  ```js
  let count = 0, hasPrev = false, prevMerge = false;
  for (i, w of items) {
    if (w.type === "separator") { if (hasPrev) prevMerge = false; continue; }
    if (w.type === "flex-separator") { hasPrev = false; prevMerge = false; continue; }
    if (!pre[i]?.content) continue;
    if (hasPrev && !prevMerge) count++;
    hasPrev = true; prevMerge = Boolean(w.merge);
  }
  ```

- `countPowerlineStartCapSlots`（仅 powerline 启用时累加）：忽略 separator；flex-separator 在已有渲染内容后挂起标志；第一个有内容的 item 计 1；之后每次在标志挂起时遇到有内容的 item 再 +1 并清除标志。
- `countPowerlineThemeSlots`（仅 powerline 且 `continueThemeAcrossLines` 时累加）：separator/flex-separator 清空“前一个可见 widget”；内容为空跳过；前一个可见 widget 的 `merge` 为假值时 +1。

## 11. widget 共用的小工具（render 期）

### 11.1 `applyMaxWidth(text, maxWidth)`（max-width.tsx）

`maxWidth && maxWidth > 0 ? truncateStyledText(text, maxWidth, { ellipsis: true }) : text`。编辑器部分（`MaxWidthEditor`、`getMaxWidthKeybind`、`getMaxWidthModifier`）属于 TUI，忽略。

### 11.2 符号覆盖（symbol-override.tsx）

```js
getSymbol(item, def) = item.character ?? def;                    // 空串 "" 也是有效覆盖
formatSymbolPrefix(item, def) = getSymbol(item, def).length > 0 ? `${symbol} ` : "";
getSlotSymbol(item, slot) = slot.id === "character" ? getSymbol(item, slot.defaultSymbol)
                                                    : item.metadata?.[slot.id] ?? slot.defaultSymbol;
```

`setSlotSymbol`、`SymbolSlotsEditor`、`getFirstGrapheme` 只用于 TUI，忽略。

### 11.3 其他

- `formatRawOrLabeledValue(item, label, value) = item.rawValue ? value : label + value`（raw-or-labeled.ts）。
- `isMetadataFlagEnabled(item, key) = item.metadata?.[key] === "true"`（严格等于字符串 `"true"`）；`toggleMetadataFlag`、`removeMetadataKeys` 只用于 TUI（metadata.ts）。
- `makeModifierText`（editor-display.ts）只用于 TUI 显示，忽略。
- `shouldInsertInput`（input-guards.ts）只用于 TUI 输入，忽略。
- hyperlink.ts：
  - `renderOsc8Link(url, text) = "\x1b]8;;" + strip(url) + "\x1b\\" + strip(text) + "\x1b]8;;\x1b\\"`，`strip` 按码点删除 U+0000–U+001F 与 U+007F–U+009F（文本里的 ESC 也会被删，残留 `[35m` 之类的字面量）。
  - `encodeGitRefForUrlPath(ref)`：按 `/` 分段，每段 `encodeURIComponent` 后用 `/` 连接。
  - `buildIdeFileUrl(path, mode)`：先把 `\` 换成 `/`；`^//([^/]+)(/.*)?$` → `${mode}://file//${host}${enc(rest ?? "/")}`；`^([A-Za-z]:)(/.*)?$` → `${mode}://file/${drive}${enc(rest ?? "/")}`；否则 `${mode}://file${enc(path)}`。`enc` = 按 `/` 分段 `encodeURIComponent` 再连接。`mode` 取 `"vscode"` 或 `"cursor"`。
  - `encodeURIComponent`：UTF-8 字节百分号编码（大写十六进制），不编码 `A–Z a–z 0–9 - _ . ! ~ * ' ( )`。
- color-sanitize.ts（`sanitizeLinesForColorLevel` 等）、powerline-settings.ts（`buildEnabledPowerlineSettings`）、powerline.ts（字体检测与安装，调用 `fc-list`、`git clone`、`install.sh`、`fc-cache`）只在 TUI 中调用，渲染期无作用。
- `getChalkColor`、`getColorDisplayName`、`getAvailable*ForUI`、`getPowerlineThemes`、`getDefaultPowerlineTheme`（`"nord-aurora"`）、`stripOscCodes`、`renderStatusLineWithInfo` 只用于 TUI。

## 12. powerline 主题表

`themeColors = POWERLINE_THEMES[theme][1|2|3]`，下标循环 `idx % 5`。原文如下（`custom` 没有颜色表）：

```js
nord:        { 1: { fg: ["black","brightWhite","brightWhite","black","black"], bg: ["bgBrightCyan","bgBrightBlack","bgBlue","bgBrightYellow","bgBrightGreen"] },
               2: { fg: ["ansi256:16","ansi256:254","ansi256:231","ansi256:231","ansi256:16"], bg: ["ansi256:73","ansi256:239","ansi256:25","ansi256:96","ansi256:152"] },
               3: { fg: ["hex:2E3440","hex:D8DEE9","hex:FDF6E3","hex:2E3440","hex:2E3440"], bg: ["hex:88C0D0","hex:4C566A","hex:5E81AC","hex:B48EAD","hex:A3BE8C"] } },
"nord-aurora": { 1: { fg: ["brightWhite","black","black","black","black"], bg: ["bgRed","bgBrightYellow","bgBrightBlue","bgGreen","bgBrightMagenta"] },
               2: { fg: ["ansi256:231","ansi256:16","ansi256:231","ansi256:16","ansi256:16"], bg: ["ansi256:131","ansi256:220","ansi256:68","ansi256:108","ansi256:176"] },
               3: { fg: ["hex:ECEFF4","hex:2E3440","hex:FDF6E3","hex:2E3440","hex:2E3440"], bg: ["hex:BF616A","hex:EBCB8B","hex:5E81AC","hex:A3BE8C","hex:B48EAD"] } },
monokai:     { 1: { fg: ["black","brightWhite","black","white","black"], bg: ["bgBrightGreen","bgBrightBlack","bgBrightYellow","bgMagenta","bgBrightCyan"] },
               2: { fg: ["ansi256:235","ansi256:255","ansi256:235","ansi256:16","ansi256:235"], bg: ["ansi256:148","ansi256:238","ansi256:186","ansi256:141","ansi256:81"] },
               3: { fg: ["hex:272822","hex:F8F8F2","hex:272822","hex:272822","hex:272822"], bg: ["hex:A6E22E","hex:49483E","hex:E6DB74","hex:AE81FF","hex:66D9EF"] } },
solarized:   { 1: { fg: ["brightWhite","black","brightWhite","black","black"], bg: ["bgBlue","bgBrightYellow","bgBrightBlack","bgCyan","bgBrightWhite"] },
               2: { fg: ["ansi256:231","ansi256:234","ansi256:254","ansi256:16","ansi256:234"], bg: ["ansi256:33","ansi256:136","ansi256:240","ansi256:37","ansi256:254"] },
               3: { fg: ["hex:073642","hex:073642","hex:FDF6E3","hex:073642","hex:073642"], bg: ["hex:268BD2","hex:B58900","hex:586E75","hex:2AA198","hex:EEE8D5"] } },
minimal:     { 1: { fg: ["brightWhite","black","white","black","black"], bg: ["bgBrightBlack","bgBrightWhite","bgBlack","bgWhite","bgBrightWhite"] },
               2: { fg: ["ansi256:255","ansi256:232","ansi256:255","ansi256:232","ansi256:252"], bg: ["ansi256:240","ansi256:251","ansi256:233","ansi256:248","ansi256:236"] },
               3: { fg: ["hex:FFFFFF","hex:1C1C1C","hex:FFFFFF","hex:1C1C1C","hex:E4E4E4"], bg: ["hex:585858","hex:D0D0D0","hex:1A1A1A","hex:A8A8A8","hex:303030"] } },
dracula:     { 1: { fg: ["brightWhite","black","brightWhite","black","white"], bg: ["bgMagenta","bgBrightWhite","bgRed","bgBrightCyan","bgBrightBlack"] },
               2: { fg: ["ansi256:235","ansi256:235","ansi256:235","ansi256:235","ansi256:231"], bg: ["ansi256:141","ansi256:253","ansi256:204","ansi256:117","ansi256:236"] },
               3: { fg: ["hex:282A36","hex:282A36","hex:282A36","hex:282A36","hex:F8F8F2"], bg: ["hex:BD93F9","hex:F8F8F2","hex:FF5555","hex:8BE9FD","hex:44475A"] } },
catppuccin:  { 1: { fg: ["black","brightWhite","black","brightWhite","black"], bg: ["bgBrightMagenta","bgBrightBlack","bgBrightGreen","bgBlue","bgBrightYellow"] },
               2: { fg: ["ansi256:235","ansi256:255","ansi256:235","ansi256:235","ansi256:235"], bg: ["ansi256:176","ansi256:238","ansi256:150","ansi256:210","ansi256:111"] },
               3: { fg: ["hex:1E1E2E","hex:CDD6F4","hex:1E1E2E","hex:1E1E2E","hex:CDD6F4"], bg: ["hex:CBA6F7","hex:45475A","hex:A6E3A1","hex:F38BA8","hex:585B70"] } },
gruvbox:     { 1: { fg: ["brightWhite","black","black","brightWhite","black"], bg: ["bgRed","bgBrightYellow","bgBrightWhite","bgBlue","bgBrightGreen"] },
               2: { fg: ["ansi256:16","ansi256:235","ansi256:235","ansi256:16","ansi256:235"], bg: ["ansi256:167","ansi256:214","ansi256:246","ansi256:109","ansi256:142"] },
               3: { fg: ["hex:EBDBB2","hex:282828","hex:282828","hex:FDF6E3","hex:282828"], bg: ["hex:CC241D","hex:FABD2F","hex:A89984","hex:458588","hex:98971A"] } },
onedark:     { 1: { fg: ["black","brightWhite","black","brightWhite","black"], bg: ["bgBrightBlue","bgBrightBlack","bgBrightGreen","bgRed","bgBrightYellow"] },
               2: { fg: ["ansi256:235","ansi256:251","ansi256:235","ansi256:16","ansi256:235"], bg: ["ansi256:75","ansi256:237","ansi256:114","ansi256:204","ansi256:180"] },
               3: { fg: ["hex:282C34","hex:ABB2BF","hex:282C34","hex:282C34","hex:282C34"], bg: ["hex:61AFEF","hex:3E4452","hex:98C379","hex:E06C75","hex:E5C07B"] } },
tokyonight:  { 1: { fg: ["brightWhite","black","brightWhite","black","black"], bg: ["bgBlue","bgBrightWhite","bgMagenta","bgBrightYellow","bgBrightCyan"] },
               2: { fg: ["ansi256:16","ansi256:234","ansi256:16","ansi256:234","ansi256:234"], bg: ["ansi256:111","ansi256:248","ansi256:176","ansi256:221","ansi256:80"] },
               3: { fg: ["hex:1A1B26","hex:1A1B26","hex:1A1B26","hex:1A1B26","hex:1A1B26"], bg: ["hex:7AA2F7","hex:D5D6DB","hex:BB9AF7","hex:E0AF68","hex:7DCFFF"] } },
```

主题名区分大小写；colorLevel 0 与 1 都用表 1（level 0 时其中的命名色为空序列）。

## 13. 外部依赖

| 依赖 | 触发 | 细节 |
| --- | --- | --- |
| `/bin/sh -c "ps -o ppid= -p <pid>"` | 未设置有效 `CCSTATUSLINE_WIDTH` | 每层一次，最多 8 层；无超时 |
| `/bin/sh -c "ps -o tty= -p <pid>"` | 同上 | 每层一次 |
| `stty -F /dev/<tty> size`、`stty -f …`、`stty size < /dev/<tty>`，均 `2>/dev/null \| awk '{print $2}'` | 找到 tty 的层 | 依次尝试 |
| `tput cols 2>/dev/null` | 进程链没有得到宽度 | 读 `TERM`、`COLUMNS` |
| `custom-command` 命令 | 见 widget 规格 | 渲染器只处理它的输出 |

渲染器本身不读写文件、不访问网络、没有缓存和后台进程。

## 14. 内存与 Rust 实现建议

原版做法：每次刷新启动一个 node 进程，解析约 8 万行 bundle（含 React/Ink/zod 等 TUI 依赖），常驻数十 MB；终端宽度探测最多派生约 40 个 `/bin/sh` + `ps`/`stty`/`awk` 子进程；颜色序列通过调用 chalk 生成 `"TEST"` 字符串再用正则截取；宽度计算每个字形簇都新建 emoji-regex 正则对象并跑 `Intl.Segmenter`。

Rust 可以更省：

- 宽度探测读 `/proc/<pid>/stat` + `ioctl(TIOCGWINSZ)`，不派生子进程；只在进程链失败时才 `sh -c "tput cols"`。
- 颜色、主题、渐变预设全部用 `&'static` 表；SGR 序列直接写入输出缓冲，不经中间字符串。
- 宽度表（fullwidth/wide、S1、旗帜对、各 Unicode 属性）在开发期用 node 生成为静态有序区间数组，运行时二分查找；不链接 `regex`。纯 ASCII 文本走快速路径（可打印 ASCII 宽 1，控制字符 0）。
- 只在 `powerline.enabled && autoAlign` 时计算 maxWidths（输出不受影响）；预渲染结果每个 item 一个 `String`，按行释放不可行（autoAlign 需要全部行），但可在完成列宽后逐行渲染、输出、丢弃中间串。
- 输出整体写入一个 `Vec<u8>`，最后一次 `write_all`，避免逐行 flush。

## 15. 对照运行

用例在 `tests/ccstatusline/cases/02-render-*.json`。运行器约定（除任务给定格式外的补充）：

- 原版沿父进程链查 TTY，运行器自身若有控制终端（例如在交互终端或 Claude Code 中运行）会探测到真实宽度。未设置 `CCSTATUSLINE_WIDTH` 的用例（`flex-08`、`flex-09`、`powerline-06`）要求被测进程的祖先链上没有 TTY。`scripts/compare_ccstatusline.py` 用 `systemd-run --user --pipe` 启动被测程序，满足这一点；该脚本在只给 `COLUMNS` 时会补上同值的 `CCSTATUSLINE_WIDTH`，所以 `flex-09` 只设 `TERM=xterm`（不设 `COLUMNS`）来覆盖 `tput cols` 回退（得到 terminfo 的 80）。
- 其余用例都设置了 `CCSTATUSLINE_WIDTH`。`main-01`、`main-02` 使用默认配置，依赖 `$WORK` 不在 git 仓库中（默认第一行含 git-branch、git-changes）。`main-02` 的 `settings` 是字符串，按原样写入配置文件。`truncate-10`、`powerline-12`、`powerline-13` 通过 `custom-command` 执行 `printf`。
- 全部 88 个用例已用原版实际运行，并用 `compare_ccstatusline.py` 以原版对原版跑过（88 PASS），确认输出确定。

| 用例组 | 覆盖 |
| --- | --- |
| `colors-01..04` | 四个颜色级别下全部命名前景/背景、hex/ansi256、bold、dim、dim=parens |
| `colors-05` | 无效颜色、gray、空串 color、未知 widget |
| `colors-06` | globalBold |
| `gradient-01..03` | widget 渐变在三个级别下（预设、分隔符、空白、单色标/无效色标、CJK/emoji、dim=parens） |
| `gradient-04..07` | 整行渐变覆盖（truecolor、ansi256+bg 覆盖、ansi16 无效、截断后着色） |
| `gradient-08..12` | powerline 渐变覆盖、宽度 ≤1、无效渐变覆盖、widget 渐变色在 powerline |
| `override-01..03` | 命名色覆盖、`none`、powerline 中覆盖与忽略背景覆盖 |
| `separator-01..08` | separator widget 各种字符与跳过/弹出、defaultSeparator 各值、inheritSeparatorColors |
| `padding-01..03` | 三种 padding 边、merge/no-padding、level 0 |
| `flex-01..12` | 三种 flexMode、full-until-compact 两侧与计算来源、无宽度、tput 回退（`TERM=xterm` → 80）、`45px`、有效宽度 0、`"FLEX"` 文本 |
| `truncate-01..09` | 有效宽度 14 到 1 的逐行截断（CJK、全角/半角、emoji 簇、组合字符、零宽、OSC 8 两种结束符） |
| `truncate-10` | preserveColors 的渲染器截断 |
| `powerline-01..15` | 分隔符着色两种模式、轮换、空数组、端帽与 flex、无宽度/负宽度、截断、多行序号与 autoAlign、merge、preserveColors、dim/bold 复位、默认分隔符 |
| `theme-01..12` | 10 个主题各一个级别、custom、未知主题 |
| `main-01..07` | 配置错误徽标（schema 无效、JSON 无效）、空白行跳过与 NBSP、updatemessage、minimalistMode、全空输出、powerline 空行 |

## 16. 覆盖的 src 模块

`src/utils/renderer.ts`、`src/utils/powerline.ts`、`src/utils/powerline-settings.ts`、`src/utils/powerline-theme-index.ts`、`src/utils/separator-index.ts`、`src/utils/color-sanitize.ts`、`src/utils/colors.ts`、`src/utils/ansi.ts`、`src/utils/gradient.ts`、`src/utils/hyperlink.ts`、`src/utils/terminal.ts`、`src/utils/input-guards.ts`、`src/widgets/shared/max-width.tsx`、`src/widgets/shared/symbol-override.tsx`、`src/widgets/shared/raw-or-labeled.ts`、`src/widgets/shared/metadata.ts`、`src/widgets/shared/editor-display.ts`、`src/types/ColorLevel.ts`、`src/types/PowerlineConfig.ts`（缺省值），以及 bundle 中的 chalk 5（`node_modules/chalk/source`）、string-width、get-east-asian-width、emoji-regex、strip-ansi/ansi-regex。

## 17. 仍不确定的点

- 渐变颜色依赖 `Math.cbrt` 与 `**`（V8 的 fdlibm 移植实现）。Rust 的 `f64::cbrt`/`powf`（glibc）在最后一位上可能不同，极少数情况下 `Math.round` 结果差 1。用例覆盖了常见值；实现后建议用 node 对 `sampleGradient` 做大规模随机对照，必要时改用与 V8 相同算法的 fdlibm 移植。
- Unicode 版本：原版宽度依赖 node 24.19（ICU 78.3，Unicode 17.0）的 `\p{...}` 和 `Intl.Segmenter`。用户若用不同 node 版本运行原版，结果可能不同；Rust 以 node 24.19 生成的表为准。`unicode-segmentation` 的 Unicode 版本若低于 17，仅新增码点的字形切分可能不同。
- 孤立代理项：JS 字符串可含孤立代理（stdin JSON 的 `"\ud800"`），原版宽度规则对它有专门分支；Rust 的 `serde_json` 默认拒绝这类输入。属于 stdin 解析范围（01），本文未定义。
- `ESC` 后紧跟辅助平面字符时，原版按 UTF-16 只吞高代理（§5.1）。正常输入不会出现，未做对照。
- 未覆盖 `ps` 输出非 `pts/N` 的终端（`tty1`、串口等）的设备名解析；按 `/dev` 设备号查找应与 ps 一致，未实测。
