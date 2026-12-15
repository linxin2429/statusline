# 10 遗漏核对与跨模块规则

对象：`ccstatusline-zh` 2.2.25。本文是 01–09 号规格的完整性审查结果：先给出模块与 widget 的覆盖核对结论，再补充没有归属到任何单个规格、但影响输出字节或退出码的跨模块规则，最后列出对已有规格的修正。

## 1. 覆盖核对结论

### 1.1 widget 类型

`WIDGET_MANIFEST` 的全部类型、布局类型 `separator`/`flex-separator`、别名 `git-pr` 都有规格：

| 类型 | 规格 |
| --- | --- |
| `model`、`output-style`、`version`、`terminal-width`、`tokens-*`、`cache-hit-rate`、`cache-read`、`cache-write`、`context-*`、`session-cost`、`thinking-effort` | 04 |
| `input-speed`、`output-speed`、`total-speed`、`session-clock`、`compaction-counter`、`cache-timer`、`block-timer` | 05 |
| `session-usage`、`weekly-*usage`、`extra-usage-*`、`reset-timer`、`weekly-reset-timer` | 06 |
| `git-*`、`worktree-*` | 03 |
| `jj-*` | 08 |
| `current-working-dir`、`custom-text`、`custom-symbol`、`custom-command`、`link`、`claude-session-id`、`claude-account-email`、`sandbox-status`、`session-name`、`free-memory`、`skills`、`vim-mode`、`voice-status`、`remote-control-status` | 07 |
| `separator`、`flex-separator`，未知类型 | 02 |

所有 widget 的 `getDefaultColor()` 与 01 §6 的表逐项核对一致。代码中出现的全部 `metadata` 键（45 个）和符号槽 id（`symbolAhead` 等 12 个）在对应规格中都有说明。

### 1.2 src 模块

`/tmp/ccsl_modules.txt` 中全部非 `src/tui/` 模块都已被 01–09 覆盖，或确认只服务于 TUI。只服务于 TUI、渲染路径从不调用的模块（实现时可以忽略）：

| 模块 | 依据 |
| --- | --- |
| `src/utils/fuzzy.ts` | 只被 `filterWidgetCatalog`、locale/timezone 编辑器的搜索调用 |
| `src/widgets/shared/locale-editor.tsx`、`timezone-editor.tsx` | 只导出编辑器组件和搜索辅助函数 |
| `src/utils/global-command-resolution.ts`、`package-manager-executable.ts`、`global-package-manager.ts`、`open-url.ts`、`update-checker.ts` | 安装器与更新检查，调用点都在 TUI（如 79409 行 `checkForUpdates`） |
| `src/utils/powerline.ts` | 字体检测与安装 |
| `src/utils/powerline-settings.ts`、`src/utils/color-sanitize.ts` | 调用点在 77578 行之后的 TUI 组件 |
| `src/utils/colors.ts` 的 `getChalkColor` 等 | 调用点在 75034、75066 行（TUI） |

清单外的区域：`src/ccstatusline.ts` 主入口（80352–80573 行）已由 01、08、09 覆盖；第三方包的归属见 08 §8。第三方包里只有 `debug`（读 `DEBUG`）和 `tinyglobby`（读 `TINYGLOBBY_DEBUG`）还会读环境变量，二者只往 stderr 写调试日志，不影响 stdout。

## 2. 跨模块规则

下面的规则对所有读取 JSON、文件或子进程输出的模块都成立。各规格只在局部提到其中一部分，没有统一定义。

### 2.1 文本解码

原版把所有外部字节按 UTF-8 解码成 JS 字符串：stdin（`setEncoding("utf8")`）、配置文件与 Claude 文件（`readFile(…, "utf-8")`）、transcript、子进程 stdout（`encoding: "utf8"`）。

- 非法字节不报错，按 WHATWG 的“最大子部分”规则逐段替换为 U+FFFD。实测下列输入与 Rust `String::from_utf8_lossy`（以及 Python `decode("utf-8", "replace")`）得到的 U+FFFD 个数完全相同：`F0 9F 98`→1、`ED A0 80`→3、`C0 AF`→2、`E2 82`→1、`F4 90 80 80`→4、`80 80`→2、`FE FF`→2。所以 Rust 一律读成字节后用 `from_utf8_lossy`，不能用会报错的 `read_to_string`。stdin 的分块边界不影响结果（Node 的流式解码器会拼接跨块的多字节字符）。
- U+FFFD 本身宽度为 1。
- BOM 不会被剥离：
  - stdin 以 BOM 开头时 `input.trim()` 非空，但 `JSON.parse` 不接受 U+FEFF，结果是 `Error parsing JSON`，stdout 为空，退出码 1。serde_json 同样拒绝 BOM，只要不额外剥离即可一致。
  - 配置文件带 BOM 时走 invalid JSON 分支（01 §4）。
  - transcript 等按行解析的文件先做 JS `trim()`，文件开头的 BOM 会被去掉（05 §1.2）。

### 2.2 孤立代理项

JS 字符串是 UTF-16。JSON 中的 `"\ud800"` 这类转义会被 `JSON.parse` 接受，得到含孤立代理项的字符串。可能的来源有：stdin、配置文件、transcript（Claude Code 截断 emoji 时会写出这种转义）、`.claude.json`、技能记录。原版代码里按 UTF-16 码元切片也会产生孤立代理项，例如 03 的 PR 标题 `slice`、07 的 fish 风格路径 `part[0]`、vim-mode 的 `mode[0]`。

原版对孤立代理项的处理：

| 环节 | 行为 |
| --- | --- |
| 解析 | 合法，不报错（stdin 与配置都照常通过 schema） |
| 显示宽度 | 0。代理码元在 02 §5.3 的宽度规则里有专门分支；同一位置换成真正的 U+FFFD 时宽度是 1，flex 会因此少填一列 |
| 行是否为空 | 按非空字符算：只含孤立代理项的行照常输出 |
| 写到 stdout | `console.log` 按 UTF-8 编码，每个孤立代理项变成 `EF BF BD` |
| `JSON.stringify`（custom-command 的 stdin） | 写成小写转义 `\ud800`，不是 U+FFFD |
| `.length`、`slice` | 计为 1 个码元 |

Rust 的 `serde_json` 遇到孤立代理转义会报错。如果整份 stdin 因此被判为非法，就会从“正常输出”变成“退出码 1”，所以至少要做到：

1. **必须**：解析时接受孤立代理转义，不能让整份输入失败。
2. **必须**：输出时它是 U+FFFD，宽度计 0。
3. **尽量**：custom-command 的 stdin 里还原成 `\udXXX`；按 UTF-16 计数的截断把它计为 1 个码元。

推荐做法：用自定义的 JSON 字符串反转义，把孤立代理项编码成 WTF-8 字节 `ED A0..BF xx`（合法 UTF-8 中不会出现这种字节组合，不会产生歧义），字符串在内部按字节串（`Vec<u8>`/`Box<[u8]>`）流转。宽度和分簇函数把这 3 字节当作宽度为 0 的独立簇。最终写 stdout 时，把每个这样的序列替换为 `EF BF BD`；custom-command 序列化时写成 `\udxxx`。Claude Code 正常情况下不会产生这种输入，因此只要保证第 1、2 点就足够；第 3 点可以按实现成本取舍。

### 2.3 JSON 解析语义

所有 `JSON.parse` 的位置（stdin、配置、Claude 文件、transcript、缓存文件、技能记录、gh/glab 输出）都遵守下面的规则。Rust 若直接用 serde 的默认行为，结果会和原版不同：

| 规则 | 原版（`JSON.parse`） | serde_json 默认 | 要求 |
| --- | --- | --- | --- |
| 重复键 | 以最后一次出现为准（整个 `lines` 数组、整个 `model` 对象都会被替换） | `#[derive(Deserialize)]` 的结构体会报 duplicate field | 解析成结构体时自己实现“后者覆盖”，或先解析成保留最后值的映射 |
| 嵌套深度 | 实测 5000 层也能解析 | 128 层报错 | 关闭递归限制（`disable_recursion_limit`，配合 `serde_stacker` 防止栈溢出），或者跳过未知值时不做递归 |
| 超出 f64 范围的数字 | `1e400` → `Infinity`，`-1e400` → `-Infinity`，`1e-400` → `0` | 报 number out of range | 必须接受。结果取决于这个值落在哪里，见下文 |
| 普通小数 | 正确舍入到最近的 f64 | 默认算法最后一位可能有偏差 | 开启 `float_roundtrip` |
| 超过 2^53 的整数 | 转成 f64 | 超过 u64/i64 范围时转成 f64，范围内保持整数 | 一律按 f64 处理 |
| 顶层键 `__proto__` | stdin 顶层的 `__proto__` 经 zod `looseObject` 处理后消失，不出现在 custom-command 的 stdin 中 | 当作普通键 | 序列化 custom-command 的 stdin 时跳过名为 `__proto__` 的顶层键 |

`Infinity` 落在哪里决定了结果：

- stdin 中 schema 声明的数字字段：zod 的 `number` 拒绝非有限数，退出码 1（01 §2）。
- 配置中 schema 声明的数字字段：校验失败，使用默认配置并显示徽标。
- 未知键（stdin 顶层、配置的任何层级）：值被保留或丢弃，**不影响**合法性。
- custom-command 的 stdin：`JSON.stringify` 把 `±Infinity` 写成 `null`。
- transcript 的行：整行照常解析，由各统计函数判断非有限值（05 §13）。

custom-command stdin 中的数字必须按 JS `Number.prototype.toString` 输出：`1e+21`、`1e-7`、`-0` 写成 `0`、`1.0` 写成 `1`、`1e20` 写成 `100000000000000000000`、`5e-324`、`1.2345678901234569e+23`；字符串里的控制字符写成小写的 `\u00XX`，`/`、U+2028 和非 ASCII 字符原样输出。ryu 的输出格式与 JS 不同（如 `1e21`、`1e20`），需要用 `ryu-js` 或等价实现。

### 2.4 路径语义

原版凡是经过 `path.join`、`path.resolve`、`path.dirname` 的路径，都先在字符串层面做规范化：合并 `//`，去掉 `.`，`..` 消去前一段（不检查该目录是否存在，也不解析符号链接），去掉结尾的 `/`。`resolve` 还会拼上 `process.cwd()`。直接交给 `fs`/`execFile` 的原始字符串（如 `transcript_path`、git/jj 的 cwd）则由操作系统逐级解析。Rust 的 `PathBuf::join` 不会规范化，两种方式在 `..` 前一段不存在或是符号链接时结果不同。

| 路径 | 构造方式 |
| --- | --- |
| 配置路径（`--config` 或默认值） | `path.resolve` / `path.join(homedir, …)` |
| `CLAUDE_CONFIG_DIR`、`.claude.json`、分层 settings、`sessions` 目录 | `path.resolve` / `path.join` |
| 技能记录 `skills-<session_id>.jsonl` | `path.join(homedir, ".cache/ccstatusline/skills", "skills-" + session_id + ".jsonl")`：`session_id` 中的 `/../` 参与规范化 |
| 各类缓存（git、git-review、usage、block） | `path.join(homedir, …)` |
| transcript、子代理 transcript 所在目录 | `transcript_path` 原样；子代理目录用 `path.dirname`/`path.join` |

实测：`session_id = "/../../x"` 时读取的是 `$HOME/.cache/ccstatusline/x.jsonl`，即使 `skills/skills-` 目录不存在。

`os.homedir()`：只要设置了 `HOME`，就原样使用，空串也照用（随后 `path.join("", ".cache", …)` 得到相对进程 cwd 的路径）。没有设置 `HOME` 时才回退到 passwd 中的家目录。

本程序的处理：没有设置 `HOME` 时解析 /etc/passwd 中当前 uid 的家目录（静态 glibc 不能调用 `getpwuid_r`）；`HOME` 为空或是相对路径时报错退出，不让配置（含 custom-command）、凭据和缓存从项目目录读写。`session_id` 含 `/` 或 NUL 时不拼接技能记录路径，`--hook` 不写文件，渲染时视为没有技能记录。这两处与原版不同。

### 2.5 失败与退出码

`renderMultipleLines` 中任何未捕获的异常都会落到 `main` 的 `catch`，结果是 `Error parsing JSON: …`，退出码 1。stdout 上已有多少内容，取决于异常发生在哪个阶段：

| 阶段 | 例子 | stdout |
| --- | --- | --- |
| stdin 读取、解析、校验 | 非法 JSON、schema 不符、BOM | 空 |
| 数据准备（`getTokenMetrics` … `prefetchUsageDataIfNeeded`） | `rate_limits.*.resets_at` 超出 Date 范围 | 空 |
| `preRenderAllWidgets` | 外部写入的畸形 git-review 缓存（03 §10） | 空。所有 widget 都在第一行输出之前渲染完毕 |
| 逐行输出循环 | 原版中没有已知的触发方式 | 已输出的行保留 |
| updatemessage 写回配置 | 写临时文件失败 | 全部状态行和 message 都已输出 |

配置加载内部的失败（读取失败、迁移后写回失败）不会抛出，而是改用默认配置并显示徽标（01 §4）。

对 Rust 实现的要求：如果为了减少写入次数而把输出攒在缓冲区里，在任何退出路径（包括退出码 1）之前都必须先把缓冲区写完。

### 2.6 widget 的渲染次数与顺序

`preRenderAllWidgets` 按“先行、后 item”的顺序，对每个 item 只调用一次 `render`，这些调用全部发生在第一行输出之前；`renderStatusLine` 不会再调用 `render`。由此得出：

- 有副作用的 widget 每个 item 执行一次，不跨 item 去重。例如两个相同的 `custom-command` item 会执行两次命令，命令输出可能依赖时间或计数，不能合并。只读且输出确定的外部命令可以在同一次渲染内缓存（git、jj 的做法见 03、08）。
- 缓存文件的读写顺序与 item 顺序一致（03 的 git-cache 按命令首次出现的顺序写入）。
- 内容为空的行也会被预渲染，它们的副作用照样发生。

### 2.7 输出

每行通过一次 `console.log` 输出：`"\x1b[0m" + 行 + "\n"`。widget 文本中的 `\n` 不会被处理，会把这一行拆成两行物理输出，第二行前面没有 `\x1b[0m`，颜色序列跨行延续；制表符保持原样，不会换成 NBSP。

### 2.8 运行时版本

`ccstatusline-zh` 的入口是 `#!/usr/bin/env node`，实际用 `PATH` 中第一个 `node` 运行。本机有两个 node：nvm 的 v24.19.0（外层 `PATH` 优先找到它，所有规格都以它为准）和 `/usr/bin/node` v18.19.1。宽度规则（ICU/Unicode 版本）和 `Intl` 的输出都依赖 node 版本。

### 2.9 stdin 是 TTY

原版此时进入 TUI，并会删除配置中的 `updatemessage`。TUI 不在本次范围内，Rust 版的行为需要另行决定：建议在 stderr 提示“请用 ccstatusline-zh 打开配置界面”，退出码 1，不修改任何文件。

## 3. 对已有规格的修正

| 位置 | 修正 |
| --- | --- |
| 01 §4 流程图与要点 | 原文只写了迁移后写回配置，没有写失败分支。实测写回失败会落入外层 `catch`，结果是默认配置加徽标（could not be read），也不输出迁移生成的 updatemessage。补充了非法 UTF-8 替换为 U+FFFD 的说明 |
| 01 §5.4 | 补充：updatemessage 写回失败时异常不被吞掉，退出码 1，此前的输出保留，不执行 hook 同步 |
| 09 §2.4 | “退出码 0”补充上面这个例外 |

其他规格中可由本文回答的疑问：

- 04 §10：“默认色 gray 在 colorLevel 2 下不输出颜色序列”——原因是 `gray` 不在 `COLOR_MAP` 中（02 §3.2），这是预期行为。
- 02 §16、07 §仍不确定的点：孤立代理项的处理见 §2.2。

## 4. 覆盖的 src 模块

- `src/ccstatusline.ts`（`readStdin`、`renderMultipleLines` 的异常路径、输出方式）
- `src/utils/config.ts`（`loadSettings`、`saveSettings` 的失败路径）
- `src/utils/skills.ts`（路径构造）
- `src/widgets/CustomCommand.tsx`（stdin 序列化的 JS 语义）
- `src/utils/widget-manifest.ts`、`src/utils/widgets.ts`、`src/widgets/index.ts`（覆盖核对）
- 只服务于 TUI 的模块核对：`src/utils/fuzzy.ts`、`src/widgets/shared/locale-editor.tsx`、`src/widgets/shared/timezone-editor.tsx`、`src/utils/global-command-resolution.ts`、`src/utils/package-manager-executable.ts`、`src/utils/global-package-manager.ts`、`src/utils/open-url.ts`、`src/utils/update-checker.ts`、`src/utils/powerline.ts`、`src/utils/powerline-settings.ts`、`src/utils/color-sanitize.ts`

## 5. 仍不确定的点

- 孤立代理项按 WTF-8 处理的方案没有原型验证。重点是宽度函数、分簇和截断都要把它视为宽度为 0 的独立簇。
- `process.cwd()` 所在目录已被删除时，`path.resolve` 会抛出异常。这只影响相对路径的 `--config` 和相对路径的 `CLAUDE_CONFIG_DIR`，没有核对。
- 01 §1 提到的“渲染途中抛异常、已输出的行保留”，目前只能由 updatemessage 写回失败触发。逐行输出循环内部是否存在其他会抛异常的输入，没有逐个 widget 穷举。
