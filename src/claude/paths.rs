// 文件位置：ccstatusline 配置、Claude 配置目录、本程序缓存目录。

use crate::sys;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

static HOME: OnceLock<PathBuf> = OnceLock::new();

/// 解析主目录（见 `sys::home_dir`）并记下，入口在读写任何文件之前调用
pub fn init_home() -> Result<(), String> {
    let home = sys::home_dir()?;
    HOME.get_or_init(|| home);
    Ok(())
}

/// 主目录（绝对路径）
pub fn home_dir() -> &'static Path {
    HOME.get_or_init(|| sys::home_dir().expect("入口已用 init_home 校验主目录"))
}

/// 默认的 ccstatusline 配置路径 `$HOME/.config/ccstatusline/settings.json`
pub fn default_settings_path() -> PathBuf {
    home_dir().join(".config/ccstatusline/settings.json")
}

/// 本程序的缓存目录 `$HOME/.cache/statusline`（不负责创建）
pub fn cache_dir() -> PathBuf {
    home_dir().join(".cache/statusline")
}

/// 按字面规范化路径：去掉 `.`、消去 `..` 与前一段（不解析符号链接），相对路径以当前目录为基准
pub fn absolute(path: &Path) -> PathBuf {
    let base = if path.is_absolute() { PathBuf::new() } else { std::env::current_dir().unwrap_or_default() };
    let mut out = base;
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push("/"),
            Component::CurDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

/// Claude 配置目录：`CLAUDE_CONFIG_DIR`（非空，且不是已存在的非目录）规范化后的路径，否则 `$HOME/.claude`
pub fn claude_config_dir() -> PathBuf {
    if let Some(env_dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        let resolved = absolute(Path::new(&env_dir));
        match std::fs::metadata(&resolved) {
            Ok(meta) if !meta.is_dir() => {}
            _ => return resolved,
        }
    }
    home_dir().join(".claude")
}

/// Claude 的 `settings.json`
pub fn claude_settings_path() -> PathBuf {
    claude_config_dir().join("settings.json")
}

/// `.claude.json`：配置目录来自 `CLAUDE_CONFIG_DIR` 时在目录内，否则在其上一级（即 `$HOME/.claude.json`）
pub fn claude_json_path() -> PathBuf {
    let config_dir = claude_config_dir();
    let from_env = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).is_some_and(|v| absolute(Path::new(&v)) == config_dir);
    if from_env {
        config_dir.join(".claude.json")
    } else {
        config_dir.parent().map_or_else(|| PathBuf::from("/.claude.json"), |p| p.join(".claude.json"))
    }
}

/// 分层的 Claude 设置文件，按优先级从高到低：项目 local、项目、用户 local、用户（去重保序）
pub fn layered_settings_candidates(cwd: &Path) -> Vec<PathBuf> {
    let config_dir = claude_config_dir();
    let mut out: Vec<PathBuf> = Vec::with_capacity(4);
    for p in [
        cwd.join(".claude/settings.local.json"),
        cwd.join(".claude/settings.json"),
        config_dir.join("settings.local.json"),
        config_dir.join("settings.json"),
    ] {
        let p = absolute(&p);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_absolute() {
        assert_eq!(absolute(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(absolute(Path::new("/../x")), PathBuf::from("/x"));
    }
}
