# 03 Git 组件

本规格覆盖 ccstatusline-zh 2.2.25 的 30 个 Git 相关 widget、它们共用的 `src/utils/git.ts`（git 命令执行与持久缓存）、`src/utils/git-remote.ts`（远程 URL 解析）、`src/utils/git-review-cache.ts`（PR/MR 与 CI 缓存、后台刷新、gh/glab 调用），以及 `src/widgets/shared/git-no-git.ts`、`src/widgets/shared/git-remote.ts`。

验证方式：第 6 节的输出文本、第 2 节的缓存格式、第 5 节的 gh/ssh 调用顺序都用原版实际跑过。gh/glab/ssh 的行为用假脚本验证（记录参数、返回预设 JSON），没有访问任何真实账户。下文凡标注“实测”的结论都来自这些运行。

## 1. widget 一览

| `type` | 类 | 默认颜色 | 读 `rawValue` | 符号（`character` / metadata 槽位） | 检查 `isInsideGitWorkTree` |
| --- | --- | --- | --- | --- | --- |
| `git-branch` | GitBranchWidget | `magenta` | 是 | `character`，默认 `⎇`（U+2387） | 是 |
| `git-changes` | GitChangesWidget | `yellow` | 否 | 无 | 是 |
| `git-insertions` | GitInsertionsWidget | `green` | 否 | 无 | 是 |
| `git-deletions` | GitDeletionsWidget | `red` | 否 | 无 | 是 |
| `git-staged-files` | GitStagedFilesWidget | `green` | 是 | 无 | 是 |
| `git-unstaged-files` | GitUnstagedFilesWidget | `yellow` | 是 | 无 | 是 |
| `git-untracked-files` | GitUntrackedFilesWidget | `red` | 是 | 无 | 是 |
| `git-clean-status` | GitCleanStatusWidget | `green` | 是 | 无 | 是 |
| `git-root-dir` | GitRootDirWidget | `cyan` | 否 | 无 | 是 |
| `git-review` | GitPrWidget | `cyan` | 是 | 无 | 是 |
| `git-ci-status` | GitCiStatusWidget | `green` | 是 | 无 | 是 |
| `git-worktree` | GitWorktreeWidget | `blue` | 是 | `character`，默认 `𖠰`（U+16830，JS 源码 `"𖠰"`） | 是 |
| `git-status` | GitStatusWidget | `yellow` | 否 | metadata 槽位 `symbolConflicts`=`!`、`symbolStaged`=`+`、`symbolUnstaged`=`*`、`symbolUntracked`=`?` | 是 |
| `git-staged` | GitStagedWidget | `green` | 是 | `character`，默认 `+` | 是 |
| `git-unstaged` | GitUnstagedWidget | `yellow` | 是 | `character`，默认 `*` | 是 |
| `git-untracked` | GitUntrackedWidget | `red` | 是 | `character`，默认 `?` | 是 |
| `git-ahead-behind` | GitAheadBehindWidget | `cyan` | 是 | metadata 槽位 `symbolAhead`=`↑`、`symbolBehind`=`↓` | 是 |
| `git-conflicts` | GitConflictsWidget | `red` | 是 | `character`，默认 `⚠`（U+26A0，无 VS16） | 是 |
| `git-sha` | GitShaWidget | `gray` | 否 | 无 | 是 |
| `git-origin-owner` | GitOriginOwnerWidget | `cyan` | 否 | 无 | 否 |
| `git-origin-repo` | GitOriginRepoWidget | `cyan` | 否 | 无 | 否 |
| `git-origin-owner-repo` | GitOriginOwnerRepoWidget | `cyan` | 否 | 无 | 否 |
| `git-upstream-owner` | GitUpstreamOwnerWidget | `magenta` | 否 | 无 | 否 |
| `git-upstream-repo` | GitUpstreamRepoWidget | `magenta` | 否 | 无 | 否 |
| `git-upstream-owner-repo` | GitUpstreamOwnerRepoWidget | `magenta` | 否 | 无 | 否 |
| `git-is-fork` | GitIsForkWidget | `yellow` | 是 | 无 | 否 |
| `worktree-mode` | GitWorktreeModeWidget | `yellow` | 是 | `character`，默认 `⎇` | 不调用 git |
| `worktree-name` | GitWorktreeNameWidget | `yellow` | 否 | 无 | 不调用 git |
| `worktree-branch` | GitWorktreeBranchWidget | `yellow` | 否 | 无 | 不调用 git |
| `worktree-original-branch` | GitWorktreeOriginalBranchWidget | `yellow` | 否 | 无 | 不调用 git |

所有 widget 的 `supportsColors()` 都返回 `true`。颜色、背景、粗体、padding、分隔符、整行 `\x1b[0m` 前缀、空格替换为 NBSP（U+00A0）等由通用渲染器处理，见渲染规格。`render()` 返回 `null` 与返回 `""` 在渲染器中等价（`render(...) ?? ""`），都表示该 widget 不显示。实测 colorLevel 2 下 `gray` 没有产生颜色序列（见用例 `03-git-colors-01`），这是颜色模块的映射行为。

### 1.1 用到的 widget item 字段

| 字段 | 用途 |
| --- | --- |
| `rawValue` | 见上表。真值判断（`item.rawValue ? … : …`），缺省为假。 |
| `character` | `getSymbol(item, def) = item.character ?? def`。`formatSymbolPrefix` 在符号非空时返回 `符号 + " "`，符号为 `""` 时返回 `""`。 |
| `maxWidth` | 只有 `git-branch`、`git-root-dir` 使用，见 4.1。 |
| `metadata` | `Record<string,string>`。布尔开关一律用 `item.metadata?.[key] === "true"` 判断，其他值（`"TRUE"`、`"1"`、缺省）都视为关闭。 |

metadata 键汇总：

| 键 | widget | 含义 |
| --- | --- | --- |
| `hideNoGit` | 所有检查 `isInsideGitWorkTree` 的 widget | 把“无 Git”类提示改为 `null`。各 widget 还有其他提示是否受它控制，见第 6 节。 |
| `linkToRepo` | `git-branch` | 分支名链接到 origin 的分支页面 |
| `linkToGitHub` | `git-branch` | 旧键：仅当 `metadata.linkToRepo === undefined` 且 `linkToGitHub === "true"` 时生效。`linkToRepo: "false"` 会屏蔽旧键 |
| `linkToIDE` | `git-root-dir` | 值为 `"vscode"` 或 `"cursor"` 时生成 IDE 链接；其他值忽略 |
| `linkToCursor` | `git-root-dir` | 旧键：`linkToIDE` 不是合法模式且 `linkToCursor === "true"` 时按 `cursor` |
| `hideStatus` / `hideTitle` | `git-review` | 隐藏状态段 / 标题段 |
| `symbolConflicts` / `symbolStaged` / `symbolUnstaged` / `symbolUntracked` | `git-status` | 槽位符号，`item.metadata?.[id] ?? 默认`，可为 `""` |
| `symbolAhead` / `symbolBehind` | `git-ahead-behind` | 同上 |
| `hideNoRemote` | origin/upstream 6 个 widget | 把 `no remote` / `no upstream` 改为 `null` |
| `linkToRepo` | origin/upstream 6 个 widget | 文本链接到仓库网页 |
| `ownerOnlyWhenFork` | `git-origin-owner-repo` | 是 fork 时只显示 owner |
| `hideWhenNotFork` | `git-is-fork` | 非 fork 时返回 `null` |

### 1.2 用到的 Claude Code stdin 字段

| 字段 | 用途 |
| --- | --- |
| `cwd`、`workspace.current_dir`、`workspace.project_dir` | 决定 git 工作目录，见 2.1 |
| `worktree`（对象或 `null`）及其 `name`、`branch`、`original_branch` | `worktree-*` 四个 widget。`worktree.path`、`worktree.original_cwd` 在 schema 中存在但不被读取 |

stdin schema（`StatusJSONSchema`）要求这些字段为字符串、`worktree` 为对象或 `null`，类型不符时整个程序报错退出，属于主流程规格。

### 1.3 settings 字段

| 字段 | 用途 |
| --- | --- |
| `gitCacheTtlSeconds` | 数字，schema 限定 0..60，默认 5。见 2.3 |
| `minimalistMode` | 为真时渲染器对每个 item 传入 `{ ...widget, rawValue: true }`，所以所有读取 `rawValue` 的 Git widget 都按 rawValue 渲染（见用例 `03-git-minimalist-01`） |
| `lines` | 只要任意一行含 `type === "git-ci-status"` 的 item，`context.gitReviewNeedsChecks = true`，影响 `git-review` 的缓存读取，见 5.5 |

### 1.4 可以忽略的部分

- `context.isPreview` 只在 TUI 中为真，状态栏命令中恒为 `false`。各 widget 的预览分支不需要实现。
- `getEditorDisplay`、`handleEditorAction`、`renderEditor`、`getCustomKeybinds`、`getDescription`、`getDisplayName`、`getCategory`、`supportsRawValue` 只服务 TUI，忽略。
- 各 widget 的 `getNumericValue` 在整个 bundle 中没有调用方，忽略。

## 2. `src/utils/git.ts`

### 2.1 工作目录 `resolveGitCwd`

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

返回的是原字符串（不 trim、不规范化）。`trim()` 是 JS 空白集合（含 U+FEFF、U+00A0、各种 Unicode 空格、行结束符）。返回 `undefined` 时 git 在进程当前目录执行（`execFileSync` 不传 `cwd`），持久缓存不可用（2.2）。

### 2.2 `runGit` / `runGitArgs`

```js
function runGit(command, context) {
  const args = command.trim().split(/\s+/).filter(Boolean);
  return runGitArgs(args, context, command);
}
function runGitArgs(args, context, cacheCommand) {
  const cwd2 = resolveGitCwd(context);
  const cacheToken = cacheCommand ?? args.join("\x00");
  const memoryCacheKey = `${cacheToken}|${cwd2 ?? ""}`;
  const persistentCacheKey = cacheToken;
  const metadata = getGitRepoMetadata(cwd2);
  const ttlMs = getGitCacheTtlMs(context);
  const now2 = Date.now();
  const memoryEntry = gitCommandCache.get(memoryCacheKey);
  if (memoryEntry && isCacheEntryFresh(memoryEntry, metadata, ttlMs, now2)) {
    return memoryEntry.output;
  }
  const persistentEntry = readPersistentCacheEntry(metadata, persistentCacheKey, cwd2, ttlMs, now2);
  if (persistentEntry) {
    gitCommandCache.set(memoryCacheKey, persistentEntry);
    return persistentEntry.output;
  }
  try {
    const output = execFileSync("git", args, {
      encoding: "utf8",
      stdio: ["pipe", "pipe", "ignore"],
      env: { ...process.env, GIT_OPTIONAL_LOCKS: "0" },
      windowsHide: true,
      ...cwd2 ? { cwd: cwd2 } : {}
    }).trimEnd();
    const result2 = output.length > 0 ? output : null;
    const entry = createCacheEntry(result2, metadata, now2);
    gitCommandCache.set(memoryCacheKey, entry);
    writePersistentCacheEntry(metadata, persistentCacheKey, cwd2, entry);
    return result2;
  } catch {
    const entry = createCacheEntry(null, metadata, now2);
    gitCommandCache.set(memoryCacheKey, entry);
    writePersistentCacheEntry(metadata, persistentCacheKey, cwd2, entry);
    return null;
  }
}
```

执行细节：

- 命令：`git <args>`，按 PATH 查找。环境变量为父进程全部环境加 `GIT_OPTIONAL_LOCKS=0`（避免 `git status` 刷新 index，进而改变 index mtime 导致缓存失效；Rust 必须同样设置）。不强制 `LC_ALL`。
- stdin 为管道（空），stdout 收集，stderr 丢弃。没有超时。
- Rust 实现不在这一点上与原版一致：每个 git 命令 5 秒超时（与 5.2 节的 git-review 相同），超时与其他失败一样按失败处理。git 在独立进程组中运行，超时时整个进程组被 SIGKILL 结束。
- `execFileSync` 默认 `maxBuffer` 为 1 MiB：stdout 超过 1 MiB 时子进程被杀并抛错，结果按失败处理（`null`）。要字节级一致，Rust 应在 stdout 超过 1,048,576 字节时同样视为失败。
- 输出按 UTF-8 解码（非法字节替换为 U+FFFD，与 Rust `String::from_utf8_lossy` 一致），再 `trimEnd()`（JS 空白集合，`\0` 不是空白，所以 `status -z` 末尾的 NUL 保留）。
- 退出码非 0、无法启动（cwd 不存在、git 不存在）都返回 `null`；成功但输出为空也返回 `null`。失败结果同样写入缓存。

### 2.3 缓存

两层缓存，键都是命令的“缓存 token”：`runGit` 用原始命令字符串（如 `"status --porcelain -z"`），`runGitArgs` 由调用方给出（`getRemoteInfo` 用 `` `remote get-url -- ${name}` ``）。

**进程内缓存**：`Map`，键 `token|cwd`（cwd 为 `undefined` 时用空串）。同一次渲染中同一命令只执行一次。

**持久缓存**：只在 `metadata` 不为 `null`（2.4 找到了 gitdir）时读写。

- 位置：`$HOME/.cache/ccstatusline/git-cache/git-<hash>.json`，`hash = sha256(gitDir 字符串的 UTF-8).hex 的前 16 位`。`$HOME` 来自 `os.homedir()`（Unix 上即 `HOME` 环境变量）。
- 文件格式（`JSON.stringify`，无缩进）：

```json
{"version":1,"cwd":"/abs/cwd 或 null","entries":{"<token>":{"output":"字符串或 null","createdAt":1797222689605,"headMtimeMs":1797222689317.0613,"indexMtimeMs":1797222689319.9458}}}
```

- `cwd` 是 `resolveGitCwd` 返回的原字符串（或 `null`）。读取时整个文件的 `cwd` 必须与当前 cwd 严格相等（`cache.cwd !== (cwd ?? null)` 即不可用，例如多了尾部 `/` 也不行，用例 `03-git-cache-03`）。
- 读取校验（`readPersistentCache`）：JSON 解析失败、不是对象、`version !== 1`、`cwd` 不是字符串也不是 `null`、`entries` 不是对象，都视为没有缓存。`entries` 中只保留满足 `output` 为字符串或 `null`、`createdAt` 为数字、`headMtimeMs`/`indexMtimeMs` 为数字或 `null` 的条目。
- 新鲜度：

```js
function getGitCacheTtlMs(context) {
  const ttlSeconds = context.gitCacheTtlSeconds;
  if (typeof ttlSeconds !== "number" || !Number.isFinite(ttlSeconds)) {
    return DEFAULT_GIT_CACHE_TTL_SECONDS * 1000;   // 5000
  }
  return Math.min(60, Math.max(0, ttlSeconds)) * 1000;
}
function isCacheEntryFresh(entry, metadata, ttlMs, now2) {
  if (metadata) {
    if (entry.headMtimeMs !== metadata.headMtimeMs || entry.indexMtimeMs !== metadata.indexMtimeMs) {
      return false;
    }
  }
  return ttlMs === 0 || now2 - entry.createdAt <= ttlMs;
}
```

  注意 `ttlMs === 0` 表示**永不按时间过期**，只靠 HEAD/index mtime 失效（用例 `03-git-cache-01`），不是“禁用缓存”。小数秒（如 2.5）按毫秒相乘。
- 写入（`writePersistentCacheEntry`）：每次缓存未命中执行完命令后，重新读取文件；若文件可用且 `cwd` 相同则在其 `entries` 上增改该键，否则新建 `{version:1,cwd,entries:{}}`（丢弃旧条目）。写入方式：`mkdir -p` 目录，写到临时文件 `${cachePath}.${process.pid}.${Date.now()}.tmp`，再 `rename` 覆盖。所有写入错误静默忽略。旧条目不会被清理。
- 条目的 `createdAt` 是执行前取的 `Date.now()`（整数毫秒），`headMtimeMs`/`indexMtimeMs` 来自执行前计算的 metadata。

### 2.4 gitdir 发现与 mtime（`getGitRepoMetadata`）

```js
function normalizeDirectory(candidate) {
  try {
    const resolved = path.resolve(candidate);
    const stats = fs2.statSync(resolved);
    return stats.isDirectory() ? resolved : path.dirname(resolved);
  } catch { return null; }
}
function readGitDirFile(gitFilePath) {
  try {
    const content = fs2.readFileSync(gitFilePath, "utf-8").trim();
    const match = /^gitdir:\s*(.+)$/i.exec(content);
    if (!match?.[1]) return null;
    return path.resolve(path.dirname(gitFilePath), match[1]);
  } catch { return null; }
}
function discoverGitDir(startDir) {
  let current = startDir;
  for (;;) {
    const gitPath = path.join(current, ".git");
    try {
      const stats = fs2.statSync(gitPath);
      if (stats.isDirectory()) return gitPath;
      if (stats.isFile()) return readGitDirFile(gitPath);
    } catch {}
    const parent = path.dirname(current);
    if (parent === current) return null;
    current = parent;
  }
}
```

- cwd 为空或 `normalizeDirectory` 失败时 metadata 为 `null`。
- `path.resolve` 是纯字符串规范化（相对路径基于进程 cwd，消去 `.`、`..`、重复 `/` 和尾部 `/`），不解析符号链接。Rust 不能用 `canonicalize`。
- 向上查找第一个存在的 `.git`：目录直接用（不验证是否是有效仓库，空 `.git` 目录也算）；文件则读 `gitdir:` 指针（整个内容 trim 后必须是单行 `gitdir: <path>`，大小写不敏感），解析失败返回 `null` 且**不再继续向上**。`stat` 跟随符号链接。
- metadata：`{ cachePath, headMtimeMs: mtimeMs(gitDir/HEAD) 或 null, indexMtimeMs: mtimeMs(gitDir/index) 或 null }`。对 linked worktree，gitDir 是 `.git/worktrees/<name>`，HEAD/index 也取那里的。
- `mtimeMs` 是 Node 的浮点毫秒：`sec * 1000 + nsec / 1e6`（double）。实测 `stat` 为 `1797222689.317061189` 时写出 `1797222689317.0613`。Rust 用 `(sec as f64) * 1000.0 + (nsec as f64) / 1e6` 计算，并用最短往返格式（serde_json 的 ryu）序列化，才能与原版共享缓存文件并正确比较相等。

### 2.5 命令与解析

| 函数 | 缓存 token（即 argv） | 解析 |
| --- | --- | --- |
| `isInsideGitWorkTree` | `rev-parse --is-inside-work-tree` | 输出严格等于 `"true"` |
| `getGitBranch`（GitBranch 内） | `symbolic-ref --short HEAD` | 原样；detached HEAD 时失败为 `null` |
| `getGitChangeCounts` | `diff --shortstat`，再 `diff --cached --shortstat` | 见下 |
| `getGitStatus` / `getGitFileStatusCounts` | `status --porcelain -z` | 见下 |
| `getGitAheadBehind` | `rev-list --left-right --count HEAD...@{upstream}` | 见下 |
| `getGitConflictCount` | `ls-files --unmerged` | 见下 |
| `getGitShortSha` | `rev-parse --short HEAD` | 原样 |
| GitRootDir | `rev-parse --show-toplevel` | 见 6.8 |
| GitWorktree | `rev-parse --git-dir` | 见 6.10 |
| `listRemotes` | `remote` | 按 `\n` 切分，去掉空串 |
| `getTrackingRemoteName` | `rev-parse --abbrev-ref --symbolic-full-name @{upstream}` | 见 3.3 |
| `getRemoteInfo(name)` | argv `["remote","get-url","--",name]`，token `remote get-url -- <name>` | 见 3.2 |

`parseDiffShortStat`：

```js
const insertMatch = /(\d+)\s+insertions?/.exec(stat);
const deleteMatch = /(\d+)\s+deletions?/.exec(stat);
insertions = insertMatch?.[1] ? parseInt(insertMatch[1], 10) : 0;   // deletions 同理
```

两条命令输出为 `null` 时按 `""` 处理。结果为两者之和。只认英文 `insertion(s)`/`deletion(s)`；如果 git 安装了翻译且环境是非英文 locale，原版会得到 0（本机 git 没有翻译，未能实测）。Rust 不要强制 `LC_ALL=C`，以保持相同行为。

`getGitStatus`（布尔）与 `getGitFileStatusCounts`（计数）共用同一输出：

```js
function hasRenameOrCopyStatus(line) {
  return line.startsWith("R") || line.startsWith("C") || line[1] === "R" || line[1] === "C";
}
// getGitStatus：输出为 null 时全部 false
const entries = output.split("\x00");
for (let index = 0; index < entries.length; index += 1) {
  const line = entries[index];
  if (typeof line !== "string" || line.length < 2) continue;
  if (!conflicts && /^(DD|AU|UD|UA|DU|AA|UU)/.test(line)) conflicts = true;
  if (!staged && /^[MADRCTU]/.test(line)) staged = true;
  if (!unstaged && /^.[MADRCTU]/.test(line)) unstaged = true;
  if (!untracked && line.startsWith("??")) untracked = true;
  if (staged && unstaged && untracked && conflicts) break;
  if (hasRenameOrCopyStatus(line)) index += 1;   // 跳过 -z 格式中 rename/copy 的原路径段
}
// getGitFileStatusCounts：输出为 null 时全部 0
//   "??" 开头 → untracked += 1；否则 /^[MADRCTU]/ → staged += 1，/^.[MADRCTU]/ → unstaged += 1（可同时计入）
//   同样在 rename/copy 时 index += 1
```

注意：`.` 在 JS 正则中不匹配行结束符，但条目以 NUL 分隔，第二字符不会是换行。冲突条目（如 `UU`、`AA`）同时计入 staged 与 unstaged（用例 `03-git-conflicts-01`：3 个冲突文件得到 `S:3`、`M:3`）。`git status` 默认的未跟踪模式会把全新目录折叠为一条 `dir/`。

`getGitAheadBehind`：

```js
const parts = output.split(/\s+/);
if (parts.length !== 2 || !parts[0] || !parts[1]) return null;
const ahead = parseInt(parts[0], 10);  const behind = parseInt(parts[1], 10);
if (isNaN(ahead) || isNaN(behind)) return null;
```

输出为 `null`（无 upstream、无提交等）时返回 `null`。git 输出是 `"<ahead>\t<behind>"`。

`getGitConflictCount`：

```js
const files = new Set(output.split("\n").map((line) => {
  const parts = line.split(/\s+/).slice(3);
  return parts.join(" ");
}).filter((path2) => path2.length > 0));
return files.size;          // 输出为 null 时 0
```

每行形如 `<mode> <sha> <stage>\t<path>`，按空白切分后丢掉前 3 段，剩余用单个空格连接作为路径，去重计数（同一路径的多个 stage 只算一次）。

## 3. `src/utils/git-remote.ts`

### 3.1 `parseRemoteUrl(url)`

```js
function parseRemoteUrl(url2) {
  const trimmed = url2.trim();
  if (trimmed.length === 0) return null;
  const sshMatch = !trimmed.includes("://") ? /^(?:[^@]+@)?([^:]+):(.+?)(?:\.git)?\/?$/.exec(trimmed) : null;
  if (sshMatch?.[1] && sshMatch[2]) {
    const pathSegments = sshMatch[2].split("/").filter(Boolean);
    const repo = pathSegments.at(-1);
    const owner = pathSegments.slice(0, -1).join("/");
    if (!owner || !repo) return null;
    return { host: sshMatch[1], owner, repo };
  }
  try {
    const parsedUrl = new URL(trimmed);
    const supportedProtocols = new Set(["http:", "https:", "ssh:", "git:"]);
    if (!supportedProtocols.has(parsedUrl.protocol)) return null;
    const pathname = parsedUrl.pathname.replace(/^\/+|\/+$/g, "").replace(/\.git$/, "");
    const segments = pathname.split("/").filter(Boolean);
    const repo = segments.at(-1);
    const owner = segments.slice(0, -1).join("/");
    if (!owner || !repo) return null;
    return {
      host: parsedUrl.protocol === "http:" || parsedUrl.protocol === "https:" ? parsedUrl.host : parsedUrl.hostname,
      owner, repo
    };
  } catch { return null; }
}
```

要点（均有用例 `03-git-origin-*`）：

- 不含 `://` 时按 scp 风格匹配：可选 `user@`，host 为第一个 `:` 之前的部分，path 去掉可选 `.git` 和一个结尾 `/`（惰性匹配，`a/b.git/` 得到 `b`）。scp 匹配成功但 owner 为空（如 `github.com:acme`）直接返回 `null`，不再尝试 URL 解析。不匹配（如 `../remote.git`，没有冒号）则进入 `new URL`，解析失败返回 `null`。
- URL 形式只接受 `http`/`https`/`ssh`/`git`。http(s) 的 host 用 `URL.host`（含非默认端口，如 `git.example.com:8080`；默认端口被 WHATWG URL 去掉），ssh/git 用 `URL.hostname`（不含端口）。userinfo 被丢弃。http(s) 是 WHATWG 的 special scheme，host 会被转为小写、默认端口（80/443）被去掉（`https://GitHub.COM:443/a/b` → `github.com`）；ssh/git 是非 special scheme，hostname 保持原大小写（`ssh://git@GitLab.Example.com:22/a/b` → `GitLab.Example.com`）。scp 风格的 host 也保持原样。
- pathname 是 WHATWG 规范化后的结果：空格编码为 `%20`，已有的百分号编码保持不变；去掉首尾所有 `/` 后再去掉一个 `.git` 结尾。多级路径的前面部分全部作为 owner（`group/sub`）。
- Rust 可用 `url` crate（WHATWG 实现）得到相同的 `host`/`hostname`/`pathname`。

### 3.2 `getRemoteInfo(name)`

执行 `git remote get-url -- <name>`（2.2，带缓存），输出为 `null` 或解析失败返回 `null`，否则 `{ name, url, host, owner, repo }`。

### 3.3 upstream 与 fork

```js
function getTrackingRemoteName(context) {
  const upstreamRef = runGit("rev-parse --abbrev-ref --symbolic-full-name @{upstream}", context);
  if (!upstreamRef) return null;
  const remotes = listRemotes(context).slice().sort((left, right) => right.length - left.length);
  return remotes.find((remote) => upstreamRef === remote || upstreamRef.startsWith(`${remote}/`)) ?? null;
}
function getUpstreamRemoteInfo(context) {
  const namedUpstream = getRemoteInfo("upstream", context);
  if (namedUpstream) return namedUpstream;
  const trackingRemoteName = getTrackingRemoteName(context);
  if (!trackingRemoteName) return null;
  return getRemoteInfo(trackingRemoteName, context);
}
function getForkStatus(context) {
  const origin = getRemoteInfo("origin", context);
  const upstream = getRemoteInfo("upstream", context);
  const isFork = Boolean(origin && upstream && (origin.owner !== upstream.owner || origin.repo !== upstream.repo));
  return { isFork, origin, upstream };
}
```

- 名为 `upstream` 的远程存在但 URL 无法解析时，回退到跟踪远程。
- 跟踪远程按名字长度降序（稳定排序，等长保持 `git remote` 的字母序）做前缀匹配，`a/b` 优先于 `a`（用例 `03-git-upstream-02`）。
- fork 判断只看名为 `origin` 与 `upstream` 的远程，只比较 owner、repo（区分大小写），不比较 host。

### 3.4 网页 URL

```js
buildRepoWebUrl(remote)   = `https://${remote.host}/${remote.owner}/${remote.repo}`
buildBranchWebUrl(remote, encodedBranch) = `${buildRepoWebUrl(remote)}/tree/${encodedBranch}`
```

不论原协议，一律 `https://`，host 保留第 3.1 节得到的形式（ssh 无端口，http(s) 带端口）。

## 4. 共享辅助函数

### 4.1 `applyMaxWidth`

```js
function applyMaxWidth(text, maxWidth) {
  return maxWidth && maxWidth > 0 ? truncateStyledText(text, maxWidth, { ellipsis: true }) : text;
}
```

`truncateStyledText` 属于 ansi 规格。对这里的纯文本：可见宽度不超过 `maxWidth` 时原样返回；`maxWidth <= 3` 时返回 `maxWidth` 个 `.`；否则按显示簇累加宽度，保留宽度和不超过 `maxWidth - 3` 的前缀，再加 `...`（用例 `03-git-branch-01`：`maxWidth: 10` 得到 `⎇ featu...`，`3` 得到 `...`，`2` 得到 `..`）。

### 4.2 OSC 8 链接（`src/utils/hyperlink.ts`）

```js
function stripControlChars(value) {   // 按码点删除 0x00-0x1F 与 0x7F-0x9F
  ...
}
function renderOsc8Link(url2, text) {
  return `\x1B]8;;${stripControlChars(url2)}\x1B\\${stripControlChars(text)}\x1B]8;;\x1B\\`;
}
function encodeGitRefForUrlPath(ref) {
  return ref.split("/").map((segment) => encodeURIComponent(segment)).join("/");
}
function encodeFilePathForUri(path2) {
  return path2.replace(/\\/g, "/").split("/").map((segment) => encodeURIComponent(segment)).join("/");
}
function buildIdeFileUrl(filePath, ideLinkMode) {
  const normalizedPath = filePath.replace(/\\/g, "/");
  const uncMatch = /^\/\/([^/]+)(\/.*)?$/.exec(normalizedPath);
  if (uncMatch?.[1]) {
    return `${ideLinkMode}://file//${uncMatch[1]}${encodeFilePathForUri(uncMatch[2] ?? "/")}`;
  }
  const driveMatch = /^([A-Za-z]:)(\/.*)?$/.exec(normalizedPath);
  if (driveMatch?.[1]) {
    return `${ideLinkMode}://file/${driveMatch[1]}${encodeFilePathForUri(driveMatch[2] ?? "/")}`;
  }
  return `${ideLinkMode}://file${encodeFilePathForUri(normalizedPath)}`;
}
```

`encodeURIComponent` 保留 `A-Z a-z 0-9 - _ . ! ~ * ' ( )`，其余按 UTF-8 字节编码为大写 `%XX`（`#`→`%23`，空格→`%20`，中文逐字节）。链接终止符是 ST（`ESC \`），不是 BEL。

## 5. `src/utils/git-review-cache.ts`（PR/MR 与 CI）

### 5.1 常量

| 名称 | 值 |
| --- | --- |
| `GIT_REVIEW_CACHE_TTL` | 30000 ms |
| `CLI_TIMEOUT` | 5000 ms |
| `REFRESH_LOCK_STALE_MS` | 30000 ms |
| `DEFAULT_TITLE_MAX_WIDTH` | 30 |
| `GH_PR_METADATA_FIELDS` | `url,number,title,state,reviewDecision` |
| `GH_PR_WITH_CHECKS_FIELDS` | `url,number,title,state,reviewDecision,statusCheckRollup` |
| `GIT_REVIEW_REFRESH_FLAG` | `--internal-refresh-git-review-cache` |

### 5.2 缓存文件

- 目录：`$HOME/.cache/ccstatusline/git-review/`。
- 引用 `ref`（`getCacheRef(cwd)`）：先执行 `git symbolic-ref --short HEAD`，非空则 `branch:<分支>`；否则 `git rev-parse --short HEAD`，非空则 `head:<sha>`；否则 `unknown`。
- 文件名：`git-review-<hash>.json`，`hash = sha256(cwd 的 UTF-8 + "\0" + ref).hex 前 16 位`。`cwd` 是渲染时 `resolveGitCwd(context) ?? process.cwd()` 的原字符串（不规范化）。bash 等价：`printf '%s\0%s' "$cwd" "branch:main" | sha256sum | cut -c1-16`。
- 这里的 git 调用（`runGitForCache`）与 2.2 不同：**不经过任何缓存**，参数数组形式，`cwd` 为上述字符串，`timeout: 5000`，stdin 管道、stderr 丢弃，**不加** `GIT_OPTIONAL_LOCKS`，输出 `trim()`（两端），失败返回 `""`。每次调用 `getCachedGitReviewData` 都会重新执行。
- 写入格式（`JSON.stringify`，直接覆盖写，不经临时文件）：

```json
{"version":1,"data":{"number":42,"url":"…","title":"…","state":"OPEN","reviewDecision":"","provider":"gh","checks":{"state":"failing","failing":1,"pending":2,"success":3}},"checksQueried":true}
```

  `checks` 为 `undefined` 时 JSON 中省略。`data` 为 `null` 时 `checksQueried` 强制写 `true`。
- 读取（`readCache` + `decodeCache`）：

```js
function decodeCache(content) {             // content 已 trim
  if (content.length === 0) return { data: null, checksQueried: true };
  const parsed = JSON.parse(content);
  if (typeof parsed === "object" && parsed !== null) {
    const stored = parsed;
    if (stored.version === 1 && typeof stored.checksQueried === "boolean" && (stored.data === null || isGitReviewData(stored.data))) {
      return { data: stored.data, checksQueried: stored.data === null || stored.checksQueried };
    }
  }
  if (isGitReviewData(parsed)) {             // 旧格式：直接是 data 对象
    return { data: parsed, checksQueried: parsed.checks !== undefined };
  }
  return "miss";
}
// isGitReviewData: typeof number === "number" && typeof url === "string"
// readCache: 文件不存在 → "miss"；age = Date.now() - stat.mtimeMs；stale = age > 30000；任何异常（含 JSON 解析失败）→ "miss"
```

  注意 `isGitReviewData` 只检查 `number`、`url`。`title` 或 `state` 不是字符串的缓存数据在渲染时会让原版抛 `TypeError`（`pr.title.length`），整个程序打印 `Error parsing JSON: TypeError …` 到 stderr 并以退出码 1 结束，stdout 无输出（实测）。这种缓存只能由手工构造，正常写入路径总会填 `""`。

### 5.3 渲染时读取 `getCachedGitReviewData(cwd, { includeChecks })`

```js
const cachePath = getCachePath2(cwd2, getCacheRef(cwd2, deps), deps);
const cached2 = readCache(cachePath, deps);
const needsRefresh = cached2 === "miss" || cached2.stale || includeChecks && !cached2.checksQueried;
if (needsRefresh) scheduleRefresh(cwd2, cachePath, includeChecks, deps);
return cached2 === "miss" ? null : cached2.data;
```

渲染从不同步调用 gh/glab：缓存缺失时返回 `null`，过期或缺 checks 时仍返回旧数据，同时安排后台刷新（用例 `03-git-review-09`、`03-git-review-10`）。

### 5.4 后台刷新与锁

`scheduleRefresh(cwd, cachePath, includeChecks)`：

1. `process.argv[1]`（脚本路径）为空则不刷新。
2. 建锁 `createRefreshLock`：确保缓存目录存在（失败则放弃）；锁文件 `<cachePath>.lock`；最多两次：`open(lock, "wx")`（`O_CREAT|O_EXCL`）成功即关闭并返回；失败则 `stat` 锁文件，`Date.now() - mtimeMs <= 30000` 时放弃（他人正在刷新），否则删除锁再试；`stat`/删除出错则放弃。
3. `spawn(process.execPath, [scriptPath, "--internal-refresh-git-review-cache", cwd, includeChecks ? "checks" : "metadata", lockPath], { detached: true, stdio: "ignore" })`，`unref()`，不等待。spawn 同步抛错时删除锁。子进程继承父进程环境和当前目录。

Rust 实现对应为：以自身可执行文件启动 `<exe> --internal-refresh-git-review-cache <cwd> <checks|metadata> <lockPath>`，新会话（`setsid`）、stdin/stdout/stderr 指向 `/dev/null`，不等待。

子进程入口（`main()` 最先检查，位于 `--version`、`--config` 处理之前）：

```js
const flagIndex = process.argv.indexOf(GIT_REVIEW_REFRESH_FLAG);
if (flagIndex === -1) return false;
const cwd2 = process.argv[flagIndex + 1];
const mode = process.argv[flagIndex + 2];
const lockPath = process.argv[flagIndex + 3];
if (!cwd2 || mode !== "metadata" && mode !== "checks" || !lockPath) return true;   // 参数不对：什么也不做，正常退出
refreshGitReviewCacheFromCli(cwd2, { includeChecks: mode === "checks" }, lockPath);
return true;
```

`refreshGitReviewCacheFromCli` 先按当前分支重新计算 `expectedLockPath`，执行 `fetchGitReviewData`，最后（`finally`）仅当传入的 `lockPath === expectedLockPath` 时删除锁（分支在此期间变了则锁留到 30 秒后过期）。异常不被捕获，但 `fetchGitReviewData` 内部几乎吞掉所有错误。

### 5.5 `fetchGitReviewData(cwd, { includeChecks })`

```js
const cachePath = getCachePath2(cwd2, getCacheRef(cwd2, deps), deps);
const cached2 = readCache(cachePath, deps);
if (cached2 !== "miss" && !cached2.stale && (!includeChecks || cached2.checksQueried)) return cached2.data;
const repoRef = getOriginRepoRef(cwd2, deps);
const deadline = deps.now() + CLI_TIMEOUT;
for (const provider of getProviderCandidates(cwd2, deps)) {
  if (!isCliAvailable(provider, deadline, deps)) continue;
  try {
    const data = fetchFromProvider(provider, cwd2, repoRef, includeChecks, deadline, deps);
    if (data) { writeCache(cachePath, data, includeChecks, deps); return data; }
  } catch {}
}
if (cached2 !== "miss" && cached2.data !== null) return cached2.data;   // 不重写，文件保持 stale
writeCache(cachePath, null, true, deps);
return null;
```

**origin 与 host**：

- `getOriginUrl`：`git remote get-url -- origin`（`runGitForCache`）。
- 有效 host（`getEffectiveRemoteHost`）：host 转小写；若 URL 是 SSH（小写 trim 后以 `ssh://` 开头，或不含 `://`）且 host 不含 `github`/`gitlab`，执行 `ssh -G <host>`（stdio 管道/管道/忽略，超时 5000，无 cwd），在输出中找第一行匹配 `/^hostname\s+(.+)$/i`（行先 trim），取值转小写；失败或找不到则用原 host。
- `repoRef = "https://" + 有效host + "/" + owner + "/" + repo`（origin 无法解析则 `null`）。
- `getProviderCandidates`：无 origin host → `["gh", "glab"]`；host 含 `github` → `["gh"]`；含 `gitlab` → `["glab"]`；否则依次检查 `glab auth status --hostname <host>`、`gh auth status --hostname <host>`（各自超时 5000、stdio 管道/管道/忽略、退出码 0 即通过），通过的按 glab、gh 顺序加入。
- 实测：SSH 别名 host 时 `ssh -G` 会被执行两次（`getOriginRepoRef` 与 `getProviderCandidates` 各一次）。

**CLI 调用**（全部 `execFileSync`、无 shell）：

| 步骤 | 命令 | 选项 |
| --- | --- | --- |
| 可用性 | `<cli> --version` | stdio 管道/管道/忽略，无 cwd，超时为剩余时间 |
| gh 查询 | `gh pr view [<branch> --repo <repoRef>] --json <fields>` | cwd，stdio 管道/管道/**管道**（stderr 用于错误判断），超时为剩余时间，输出 trim |
| glab 查询 | `glab mr view [<branch> --repo <repoRef>] --output json` | cwd，stdio 管道/管道/忽略，超时为剩余时间，输出 trim |

剩余时间：`remaining = deadline - now`，`<= 0` 时抛 `GitReviewDeadlineError`，否则 `max(1, min(5000, remaining))`。deadline 在 provider 循环开始前设为 `now + 5000`，所有 provider 共享。超时以 SIGTERM 结束子进程。

`fetchFromProvider`：先不带分支查询（unpinned），异常吞掉；结果为真值直接返回；否则若 `repoRef` 存在再用 `<当前分支> --repo <repoRef>` 查询（pinned，此时异常向外抛，被循环的 `try` 吞掉）。pinned 查询前若取不到当前分支（detached）返回 `null`。

gh 查询：`includeChecks` 时先用带 `statusCheckRollup` 的字段；抛错时若 `isCiFieldUnavailableError(err)` 再用不带 checks 的字段重试。判断依据是 `(err.message + "\n" + stderr).toLowerCase()` 含 `statuscheckrollup` 或 `resource not accessible by integration`。由于 Node 对非零退出生成的 `err.message` 是 `Command failed: gh pr view --json url,…,statusCheckRollup` 加 stderr，**任何非零退出都会触发重试**（实测：stderr 为 `no pull requests found` 时也重试）；超时类错误的 message 不含参数，只有 stderr 命中时才重试。输出为空返回 `null`，否则 `JSON.parse`（失败抛错）。

解析：

```js
// gh
if (typeof parsed.number !== "number" || typeof parsed.url !== "string") return null;
return { number, url,
  title: typeof parsed.title === "string" ? parsed.title : "",
  state: typeof parsed.state === "string" ? parsed.state : "",
  reviewDecision: typeof parsed.reviewDecision === "string" ? parsed.reviewDecision : "",
  provider: "gh",
  checks: computeCiRollup(parsed.statusCheckRollup) ?? undefined };
// glab
if (typeof parsed.iid !== "number" || typeof parsed.web_url !== "string") return null;
return { number: parsed.iid, url: parsed.web_url,
  title: typeof parsed.title === "string" ? parsed.title : "",
  state: typeof parsed.state === "string" ? mapGlabState(parsed.state) : "",
  reviewDecision: "", provider: "glab" };          // glab 永远没有 checks
// mapGlabState: opened→OPEN, closed→CLOSED, merged→MERGED, locked→LOCKED, 其他→toUpperCase()
```

写缓存时 `checksQueried = includeChecks`（即使 gh 回退到了不带 checks 的字段也写 `true`）。

**CI 汇总**：

```js
function classifyCheck(entry) {
  if (typeof entry.status === "string") {
    if (entry.status.toUpperCase() !== "COMPLETED") return "pending";
    const conclusion = readField(entry, "conclusion");       // 字符串则 toUpperCase，否则 ""
    if (conclusion === "SUCCESS") return "success";
    if (conclusion === "NEUTRAL" || conclusion === "SKIPPED") return "ignored";
    return "failed";
  }
  const state = readField(entry, "state");
  if (state === "SUCCESS") return "success";
  if (state === "PENDING" || state === "EXPECTED") return "pending";
  return "failed";
}
function computeCiRollup(rollup) {
  if (!Array.isArray(rollup) || rollup.length === 0) return null;
  // 跳过非对象和 null；seen 为对象条目数，为 0 返回 null
  // failing/pending/success 分别计数，ignored 不计
  const state = failing > 0 ? "failing" : pending > 0 ? "pending" : "passing";
  return { state, failing, pending, success };
}
```

实测：10 个条目（SUCCESS、IN_PROGRESS、NEUTRAL、FAILURE、state SUCCESS、PENDING、ERROR、小写 completed/skipped、`null`、`5`）得到 `{"state":"failing","failing":2,"pending":2,"success":2}`。

### 5.6 状态标签与标题

```js
function getGitReviewStatusLabel(state, reviewDecision) {
  if (state === "MERGED") return "MERGED";
  if (state === "CLOSED") return "CLOSED";
  if (reviewDecision === "APPROVED") return "APPROVED";
  if (reviewDecision === "CHANGES_REQUESTED") return "CHANGES_REQ";
  if (state === "OPEN") return "OPEN";
  return state;                       // 其他原样，包括 ""、"LOCKED"、"DRAFT"
}
function truncateTitle(title, maxWidth) {
  const limit = maxWidth ?? DEFAULT_TITLE_MAX_WIDTH;     // 调用方从不传 maxWidth，恒为 30
  if (title.length <= limit) return title;
  return `${title.slice(0, limit - 1)}…`;
}
```

`title.length` 与 `slice` 按 **UTF-16 码元**计算，不是字符或显示宽度。中文每字 1 个码元，emoji 等增补平面字符 2 个。若第 29 个码元是高代理项，`slice(0, 29)` 会留下孤立代理项，Node 输出时编码为 U+FFFD（`EF BF BD`）（用例 `03-git-review-03`）。Rust 需要先把标题转为 UTF-16 码元序列处理，再把孤立代理项替换为 U+FFFD。

## 6. 各 widget 渲染算法

以下 `hideNoGit` 表示 `metadata.hideNoGit === "true"`，“检查仓库”指 `isInsideGitWorkTree(context)`。

### 6.1 文本常量

注意括号有半角 `()` 与全角 `（）`（U+FF08/U+FF09）两种，原版不统一，必须照抄。

| widget | 不在仓库时（`hideNoGit` 为真则 `null`） | 其他特殊输出 |
| --- | --- | --- |
| `git-branch` | `⎇ 无 Git`（字面量，不受 `character` 影响） | 取不到分支（detached）也输出 `⎇ 无 Git` / `null` |
| `git-changes`、`git-insertions`、`git-deletions` | `(无 Git)` | |
| `git-staged-files`、`git-unstaged-files`、`git-untracked-files`、`git-clean-status` | `(no git)` | |
| `git-root-dir` | `无 Git` | 取不到根目录同样 |
| `git-review` | `(无 PR)` 或 `(无 MR)` | 无数据时同样 |
| `git-ci-status` | `(无 Git)` | 无 checks 时 `-`（不受 hideNoGit 影响） |
| `git-worktree` | `𖠰 无 Git`（字面量） | 无法识别 worktree 时同样 |
| `git-status`、`git-staged`、`git-unstaged`、`git-untracked`、`git-ahead-behind`、`git-conflicts`、`git-sha` | `（无 Git）` | ahead-behind 无 upstream：`(no upstream)`（hideNoGit 时 `null`）；sha 无提交：`(no commit)`（hideNoGit 时 `null`） |
| origin 三个 | 不检查仓库 | 无 origin：`no remote`（`hideNoRemote` 时 `null`） |
| upstream 三个 | 不检查仓库 | 无 upstream：`no upstream`（`hideNoRemote` 时 `null`） |
| `git-is-fork` | 不检查仓库 | |

### 6.2 `git-branch`

```js
const prefix = formatSymbolPrefix(item, "⎇");
if (!isInsideGitWorkTree(context)) return hideNoGit ? null : "⎇ 无 Git";
const branch = runGit("symbolic-ref --short HEAD", context);
if (!branch) return hideNoGit ? null : "⎇ 无 Git";
const displayText = applyMaxWidth(item.rawValue ? branch : `${prefix}${branch}`, item.maxWidth);
if (isLink) {                         // linkToRepo === "true"，或 linkToRepo 未定义且 linkToGitHub === "true"
  const origin = getRemoteInfo("origin", context);
  if (origin) return renderOsc8Link(buildBranchWebUrl(origin, encodeGitRefForUrlPath(branch)), displayText);
}
return displayText;
```

截断在链接包装之前，所以省略号在链接文本内。尚无提交的仓库也能取到分支名（用例 `03-git-branch-03`）。无 origin 时输出纯文本。

### 6.3 `git-changes` / `git-insertions` / `git-deletions`

检查仓库后取 `getGitChangeCounts`：`(+${ins},-${del})`、`+${ins}`、`-${del}`。干净仓库为 `(+0,-0)`、`+0`、`-0`。

### 6.4 `git-staged-files` / `git-unstaged-files` / `git-untracked-files`

检查仓库后取 `getGitFileStatusCounts`：默认 `S:${n}`、`M:${n}`、`?:${n}`；rawValue 时只输出数字。为 0 也输出。

### 6.5 `git-clean-status`

检查仓库后：`clean = !staged && !unstaged && !untracked && !conflicts`（`getGitStatus`）。默认 `✓`/`✗`；rawValue 为 `clean`/`dirty`。

### 6.6 `git-status`

检查仓库后取 `getGitStatus`，四项全假返回 `null`。否则按 冲突、暂存、未暂存、未跟踪 的顺序拼接各自槽位符号（无分隔符）。槽位符号 `item.metadata?.[id] ?? 默认`，可以是 `""`。不读 `rawValue`，不读 `character`。

### 6.7 `git-staged` / `git-unstaged` / `git-untracked`

检查仓库后取 `getGitStatus` 的对应布尔；为假返回 `null`；为真时 rawValue 输出 `true`，否则输出 `getSymbol(item, 默认)`（注意不是 `formatSymbolPrefix`，没有空格；`character: ""` 时输出空串）。

### 6.8 `git-root-dir`

```js
if (!isInsideGitWorkTree(context)) return hideNoGit ? null : "无 Git";
const rootDir = runGit("rev-parse --show-toplevel", context);
if (!rootDir) return hideNoGit ? null : "无 Git";
const name = applyMaxWidth(this.getRootDirName(rootDir), item.maxWidth);
if (ideLinkMode) return renderOsc8Link(buildIdeFileUrl(rootDir, ideLinkMode), name);
return name;
// getRootDirName：去掉结尾的 [\\/]+（结果为空则用原值），按 [\\/] 切分去空，取最后一段；没有则返回规范化后的值
```

`rev-parse --show-toplevel` 返回解析过符号链接的绝对路径。链接用完整根路径，显示文本用目录名（截断只作用于显示文本）。`ideLinkMode`：`metadata.linkToIDE` 为 `vscode`/`cursor` 时取之；否则 `linkToCursor === "true"` 时为 `cursor`；否则无。`rawValue` 不读。

### 6.9 `git-review`

```js
const showStatus = !isMetadataFlagEnabled(item, "hideStatus");
const showTitle = !isMetadataFlagEnabled(item, "hideTitle");
if (!isInsideGitWorkTree(context)) return hideNoGit ? null : `(无 ${resolvePrNoun(null, context)})`;
const cwd2 = resolveGitCwd(context) ?? process.cwd();
const prData = getCachedGitReviewData(cwd2, { includeChecks: context.gitReviewNeedsChecks ?? false });
if (!prData) return hideNoGit ? null : `(无 ${resolvePrNoun(null, context)})`;
return buildDisplay2(item, prData, showStatus, showTitle, resolvePrNoun(prData, context));

function resolvePrNoun(pr, context) {
  if (pr?.provider === "glab") return "MR";
  if (pr?.provider === "gh") return "PR";
  if (pr) {
    const url2 = pr.url.toLowerCase();
    if (url2.includes("/-/merge_requests/") || url2.includes("gitlab")) return "MR";
  } else {
    const origin = getRemoteInfo("origin", context);         // 2.2 的带缓存版本
    if (origin?.host.toLowerCase().includes("gitlab")) return "MR";
  }
  return "PR";
}
function buildDisplay2(item, pr, showStatus, showTitle, noun) {
  const linkText = item.rawValue ? `#${pr.number}` : `${noun} #${pr.number}`;
  const parts = [renderOsc8Link(pr.url, linkText)];
  if (showStatus) {
    const status = getGitReviewStatusLabel(pr.state, pr.reviewDecision);
    if (status.length > 0) parts.push(status);
  }
  if (showTitle && pr.title.length > 0) parts.push(truncateTitle(pr.title));
  return parts.join(" ");
}
```

`#${pr.number}` 用 JS 数字转字符串（整数即十进制）。rawValue 只去掉名词，状态和标题照常显示。状态和标题不在链接内、不经 `stripControlChars`。`item.maxWidth` 不作用于本 widget。

### 6.10 `git-ci-status`

```js
if (!isInsideGitWorkTree(context)) return hideNoGit ? null : "(无 Git)";
const cwd2 = resolveGitCwd(context) ?? process.cwd();
const checks3 = getCachedGitReviewData(cwd2, { includeChecks: true })?.checks;
if (!checks3) return "-";
if (item.rawValue) return checks3.state;
const parts = [];
if (checks3.failing > 0) parts.push(`✗${checks3.failing}`);
if (checks3.pending > 0) parts.push(`●${checks3.pending}`);
if (checks3.success > 0) parts.push(`✓${checks3.success}`);
return parts.length > 0 ? parts.join(" ") : `${SYMBOLS[checks3.state]}0`;
// SYMBOLS = { success: "✓", passing: "✓", failing: "✗", pending: "●" }
```

同一次渲染里 `git-review` 与 `git-ci-status` 各自调用一次 `getCachedGitReviewData`（各自执行 `symbolic-ref`、读缓存、可能各自尝试建锁；锁保证最多一个刷新子进程）。

### 6.11 `git-worktree`

```js
const prefix = formatSymbolPrefix(item, "𖠰");
if (!isInsideGitWorkTree(context)) return hideNoGit ? null : "𖠰 无 Git";
const worktree = this.getGitWorktree(context);
if (worktree) return item.rawValue ? worktree : `${prefix}${worktree}`;
return hideNoGit ? null : "𖠰 无 Git";

getGitWorktree(context) {
  const worktreeDir = runGit("rev-parse --git-dir", context);
  if (!worktreeDir) return null;
  const normalizedGitDir = worktreeDir.replace(/\\/g, "/");
  if (normalizedGitDir.endsWith("/.git") || normalizedGitDir === ".git") return "main";
  const repoMarker = ".git/worktrees/";
  const repoMarkerIndex = normalizedGitDir.lastIndexOf(repoMarker);
  if (repoMarkerIndex !== -1) {
    const worktree2 = normalizedGitDir.slice(repoMarkerIndex + repoMarker.length);
    return worktree2.length > 0 ? worktree2 : null;
  }
  const bareMarker = "/worktrees/";
  const bareMarkerIndex = normalizedGitDir.lastIndexOf(bareMarker);
  if (bareMarkerIndex === -1) return null;
  const worktree = normalizedGitDir.slice(bareMarkerIndex + bareMarker.length);
  return worktree.length > 0 ? worktree : null;
}
```

`rev-parse --git-dir` 在仓库根目录输出相对的 `.git`，在子目录输出绝对路径。子模块的 git-dir 为 `<super>/.git/modules/<name>`，返回 `null`，输出 `𖠰 无 Git`（用例 `03-git-worktree-05`）。

### 6.12 `git-ahead-behind`

```js
if (!isInsideGitWorkTree(context)) return hideNoGit ? null : "（无 Git）";
const result2 = getGitAheadBehind(context);
if (!result2) return hideNoGit ? null : "(no upstream)";
if (result2.ahead === 0 && result2.behind === 0) return null;
if (item.rawValue) return `${result2.ahead},${result2.behind}`;
// 默认：ahead > 0 时 `${aheadSymbol}${ahead}`，behind > 0 时 `${behindSymbol}${behind}`，直接拼接
```

### 6.13 `git-conflicts`

检查仓库后 `count = getGitConflictCount`；rawValue 输出 `${count}`，否则 `${formatSymbolPrefix(item, "⚠")}${count}`。为 0 也输出（`⚠ 0`）。

### 6.14 `git-sha`

检查仓库后 `sha = runGit("rev-parse --short HEAD")`；有值原样输出，否则 `hideNoGit ? null : "(no commit)"`。缩写长度由 git 决定（`core.abbrev`，默认按对象数自动，至少 7）。

### 6.15 origin / upstream 六个 widget

```js
const remote = getRemoteInfo("origin", context);        // upstream 系列用 getUpstreamRemoteInfo(context)
if (!remote) return hideNoRemote ? null : "no remote";  // upstream 系列为 "no upstream"
const text = …;          // owner / repo / `${owner}/${repo}`
if (linkToRepo) return renderOsc8Link(buildRepoWebUrl(remote), text);
return text;
```

`git-origin-owner-repo` 额外：`ownerOnlyWhenFork` 为真且 `getForkStatus(context).isFork` 时 `text = origin.owner`；链接仍指向 origin 仓库。只有该选项打开时才会调用 `getForkStatus`。

### 6.16 `git-is-fork`

```js
const forkStatus = getForkStatus(context);
if (forkStatus.isFork) return item.rawValue ? "true" : "isFork: true";
if (hideWhenNotFork) return null;
return item.rawValue ? "false" : "isFork: false";
```

不检查仓库，非 git 目录输出 `isFork: false`。

### 6.17 `worktree-mode` / `worktree-name` / `worktree-branch` / `worktree-original-branch`

只读 stdin，不调用 git，不受 `hideNoGit` 影响。

```js
// worktree-mode
const worktree = context.data?.worktree;
const isInWorktree = worktree !== undefined && worktree !== null;   // 空对象 {} 也算
if (item.rawValue) return isInWorktree ? "true" : "false";
if (!isInWorktree) return null;
const symbol2 = getSymbol(item, "⎇");
return symbol2.length > 0 ? symbol2 : null;
// worktree-name / worktree-branch / worktree-original-branch
return context.data?.worktree?.name ?? null;       // 分别为 .branch、.original_branch；空串原样返回（等同隐藏）
```

## 7. 外部依赖汇总

| 类别 | 内容 |
| --- | --- |
| 命令 | `git`（2.2：无超时、加 `GIT_OPTIONAL_LOCKS=0`、stderr 丢弃、1 MiB 输出上限；5.2：超时 5 s、不加环境变量）；`gh`、`glab`（`--version`、`auth status --hostname <h>`、`pr view` / `mr view`，超时 ≤5 s，仅在后台刷新子进程中）；`ssh -G <host>`（超时 5 s，仅后台子进程）；自身（`--internal-refresh-git-review-cache`，detached） |
| 读文件 | 从 cwd 向上的 `.git`（目录或 `gitdir:` 文件）；`<gitdir>/HEAD`、`<gitdir>/index` 的 mtime；`~/.cache/ccstatusline/git-cache/git-<h16>.json`；`~/.cache/ccstatusline/git-review/git-review-<h16>.json` 及其 mtime；`.lock` 文件 mtime |
| 写文件 | git-cache（临时文件 + rename）；git-review 缓存（直接写）；`.lock`（`O_EXCL` 创建、刷新后删除、30 s 视为过期） |
| 网络 | 渲染进程本身不访问网络；后台子进程通过 gh/glab 访问代码托管平台 API |
| 环境变量 | `HOME`（缓存目录）、`PATH`（查找命令）；其余原样传给子进程 |

## 8. 内存与实现建议

原版做法：

- 每个不同的 git 命令启动一个 `git` 子进程并用 `execFileSync` 同步收集全部 stdout（最大 1 MiB）；`git status --porcelain -z` 在大仓库中可能接近这个上限，超过即失败。
- 每次缓存未命中都完整读、解析、改写一次 git-cache JSON 文件（一次渲染 N 个命令就读写 N 次）。
- 每个 `git-review`/`git-ci-status` 实例各执行 1-2 次无缓存的 `git symbolic-ref`/`rev-parse`。
- 每个 `runGit` 调用都重新向上查找 `.git` 并 `stat` HEAD/index。
- Node 运行时本身常驻数十 MB。

Rust 可以更省的地方（不改变输出）：

- 每次进程只计算一次 cwd、gitdir、metadata，命令结果放在小的 `HashMap` 里。
- git-cache 文件只读一次；把本次新增条目合并后在渲染结束时写一次（同样用临时文件 + rename）。
- `status --porcelain -z` 用固定小缓冲流式读取并边读边统计（只需统计 4 个计数和 4 个布尔），同时累计字节数，超过 1,048,576 字节时按失败处理（与原版一致）并杀掉子进程。但若该输出需要写入持久缓存（原版会缓存整个字符串），则仍需保留文本；可以只在输出不超过 1 MiB 时保留，内存上限因此固定为 1 MiB。
- `ls-files --unmerged` 只需对路径去重计数；`diff --shortstat` 输出很短。
- 只为布局中实际出现的 widget 执行对应命令；`git-review` 与 `git-ci-status` 共用一次 ref 计算和缓存读取（输出一致，但锁只尝试一次——原版第二次尝试必然因锁存在而放弃，结果相同）。
- 后台刷新子进程是自身可执行文件，不常驻；git-review 的 JSON 很小。

## 9. 对照用例

全部位于 `tests/ccstatusline/cases/`，每个 widget 一行，行首用 `custom-text` 写 `<标签>=` 以区分（widget 返回 `null` 时该行只剩标签）。除 `03-git-colors-01` 外 `colorLevel` 都为 0。setup 中提交时间固定为 `2024-01-01T00:00:00Z`，所以 SHA 稳定。每个用例都用原版在隔离 HOME 下跑过两遍，输出一致。

| 用例 | 覆盖点 |
| --- | --- |
| `03-git-nogit-01..04` | 非 git 目录各 widget 默认文本、hideNoGit/hideNoRemote/hideWhenNotFork、rawValue、cwd 不存在 |
| `03-git-branch-01..04` | 前缀、rawValue、character、maxWidth、linkToRepo/linkToGitHub、detached、空仓库、无 origin、带端口 https 远程、中文分支编码 |
| `03-git-changes-01..03` | 暂存+未暂存合计、干净仓库、仅删除 |
| `03-git-status-01..02` | porcelain 解析（MM、rename、删除、未跟踪目录）、计数、标志、符号覆盖、干净仓库 |
| `03-git-conflicts-01` | 冲突计数、git-status 冲突符号 |
| `03-git-ahead-behind-01..03` | 领先落后、rawValue、符号槽位、相等返回 null、无 upstream |
| `03-git-sha-01` | 无提交仓库 |
| `03-git-root-dir-01` | 目录名、IDE 链接三种来源、非法模式、编码、maxWidth |
| `03-git-worktree-01..05` | 仓库根、子目录、linked worktree、bare 仓库 worktree、子模块 |
| `03-git-origin-01..10` | 远程 URL 各种形式 |
| `03-git-upstream-01..05` | upstream 远程、跟踪远程、fork 判断、ownerOnlyWhenFork |
| `03-git-review-01..10` | PR/MR 缓存读取、状态标签、标题截断、旧格式、空文件、data=null、detached 键、缺缓存与过期时的后台刷新、CI 输出 |
| `03-git-cache-01..05` | git-cache 命中（TTL=0）、TTL 过期、cwd 不一致、mtime 不一致、`gitdir:` 文件 |
| `03-git-cwd-01..02` | cwd 回退顺序 |
| `03-git-wtmode-01..04` | worktree-* 四个 widget |
| `03-git-minimalist-01` | minimalistMode 对 Git widget 的影响 |
| `03-git-colors-01` | 默认颜色 |

用例对运行环境的假设：

- `$WORK` 不位于任何 git 仓库之内（否则向上查找会找到外层仓库，非 git 用例的输出会变化）；`$WORK` 的目录名为 `work`（`03-git-minimalist-01`、`03-git-colors-01` 的根目录名）。
- `git` 2.x 可用，`git init -b` 可用，`git submodule add` 用 `-c protocol.file.allow=always`。
- `03-git-review-09`、`03-git-review-10` 会让原版在后台启动刷新子进程。在隔离 HOME 中 gh 没有登录凭据，`gh pr view` 会直接失败，不访问网络；输出与子进程结果无关。验证时我用会失败的 gh/glab/ssh 假脚本挡在 PATH 前面。
- git-review 用例的 setup 用 `printf '%s\0%s' "$WORK" "<ref>" | sha256sum` 计算缓存文件名，要求 stdin 的 `cwd` 与 setup 中的 `$WORK` 替换为同一字符串。git-cache 用例同理（哈希的是 `$WORK/.git` 或 `gitdir:` 解析结果）。

## 10. 覆盖的 src 模块

- `src/utils/git.ts`
- `src/utils/git-remote.ts`
- `src/utils/git-review-cache.ts`
- `src/utils/hyperlink.ts`（`renderOsc8Link`、`encodeGitRefForUrlPath`、`buildIdeFileUrl` 部分）
- `src/widgets/shared/git-no-git.ts`
- `src/widgets/shared/git-remote.ts`
- `src/widgets/shared/metadata.ts`（`isMetadataFlagEnabled`）
- `src/widgets/shared/symbol-override.tsx`（`getSymbol`、`formatSymbolPrefix`、`getSlotSymbol`）
- `src/widgets/shared/max-width.tsx`（`applyMaxWidth`）
- `src/widgets/GitBranch.ts`、`GitChanges.ts`、`GitInsertions.ts`、`GitDeletions.ts`、`GitStagedFiles.ts`、`GitUnstagedFiles.ts`、`GitUntrackedFiles.ts`、`GitCiStatus.ts`、`GitCleanStatus.ts`、`GitRootDir.ts`、`GitPr.ts`、`GitWorktree.ts`、`GitStatus.ts`、`GitStaged.ts`、`GitUnstaged.ts`、`GitUntracked.ts`、`GitAheadBehind.ts`、`GitConflicts.ts`、`GitSha.ts`、`GitOriginOwner.ts`、`GitOriginRepo.ts`、`GitOriginOwnerRepo.ts`、`GitUpstreamOwner.ts`、`GitUpstreamRepo.ts`、`GitUpstreamOwnerRepo.ts`、`GitIsFork.ts`、`GitWorktreeMode.ts`、`GitWorktreeName.ts`、`GitWorktreeBranch.ts`、`GitWorktreeOriginalBranch.ts`
- 主入口中与本部分相关的片段：`handleGitReviewRefresh`、`context.gitCacheTtlSeconds` / `gitReviewNeedsChecks` 的构造

## 11. 仍不确定的点

1. `git diff --shortstat` 在装有 git 翻译且 locale 非英文时会本地化，原版正则会得到 0。本机 git 没有翻译文件，未能实测；规格要求 Rust 不改 locale 以保持一致。
2. gh/glab 的真实输出只用假脚本模拟。`statusCheckRollup` 条目字段（`status`/`conclusion`/`state`）按原版代码与 gh 文档推断；glab `mr view --output json` 的字段（`iid`、`web_url`、`title`、`state`）同样未用真实 glab 验证。
3. 后台刷新的时序（子进程何时写缓存）不影响本次输出，但影响下一次渲染；没有设计跨两次运行的对照用例。
4. git-review 缓存中由外部写入的不规范数据（如 `checks.failing` 为字符串、`checks.state` 不在符号表中会输出 `undefined0`、`title` 缺失导致崩溃）只按代码描述，Rust 是否要逐一复现这些 JS 隐式转换行为需要主流程决定；正常路径写出的缓存不会出现这些情况。
5. `maxWidth` 为非整数（如 5.5）时 `truncateStyledText` 的行为依赖 ansi 模块的宽度比较，未单独测试。
6. 原版在 `stdout` 超过 1 MiB 时失败的结论来自 Node `execFileSync` 默认 `maxBuffer`，没有构造超大仓库实测。
7. `$WORK` 位于符号链接路径下（如 macOS 的 `/tmp`）时，`rev-parse --show-toplevel` 返回真实路径，`git-root-dir` 的链接会与 `$WORK` 字符串不同；用例在 Linux `/tmp` 下运行，不受影响。
