#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "$0")/.."
root=$(pwd -P)
plugin="$root/plugins/statusline"
id=statusline@statusline-local
for tool in cargo jq codex claude; do
    command -v "$tool" >/dev/null || { echo "找不到 $tool" >&2; exit 1; }
done

cargo build --release --locked
binary="${CARGO_TARGET_DIR:-target}/x86_64-unknown-linux-gnu/release/statusline"
version=$("$binary" --version)
for manifest in "$plugin"/.{codex,claude}-plugin/plugin.json; do
    jq -e --arg version "$version" '.name == "statusline" and .version == $version' "$manifest" >/dev/null ||
        { echo "$manifest 与 statusline $version 不匹配" >&2; exit 1; }
done

# Claude Code 从本地插件目录直接加载。替换文件时允许已有进程继续运行。
mkdir -p "$plugin/bin"
tmp=$(mktemp "$plugin/bin/.statusline.XXXXXXXX")
trap 'rm -f -- "$tmp"' EXIT
install -m 755 "$binary" "$tmp"
mv -fT "$tmp" "$plugin/bin/statusline"

codex plugin marketplace add "$root"
cache=$(codex plugin add "$id" --json | jq -er '.installedPath')
test -x "$cache/bin/statusline"
cmp "$binary" "$cache/bin/statusline"
cmp "$plugin/codex.mcp.json" "$cache/codex.mcp.json"

claude plugin install statusline --marketplace "$root" --scope user
folder=$(claude plugin list --json | jq -er --arg id "$id" '
    .[] | select(.id == $id and .scope == "user" and .enabled) | .readFromFolder // .installPath')
test -x "$folder/bin/statusline"
cmp "$binary" "$folder/bin/statusline"

echo "已安装 $id ($version)。首次使用请按 README 设置两端的状态栏。"
jq -n --arg path "$folder/bin/statusline" '{statusLine: {type: "command", command: ($path | @sh), padding: 0}}'
