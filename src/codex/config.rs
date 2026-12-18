// 状态栏配置的缓存：Codex 进程常驻并每秒读取状态栏，配置文件的元数据（设备号、inode、大小、修改和变更时间，
// 或读取元数据失败的原因，包括文件不存在）不变时沿用上次的解析结果，不重新读取文件。
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::claude::settings::{Settings, load_settings};
use crate::claude::widgets::{Widget, transcript};
use crate::progress::FileStamp;

/// Codex 模式的配置与是否显示 `⚠ invalid config` 徽标
pub(super) struct Loaded {
    pub(super) settings: Settings,
    pub(super) invalid: bool,
    pub(super) speed: bool,
    pub(super) git: bool,
}

/// `load_settings` 的结果换成 Codex 的行
pub(super) fn load(path: &Path) -> Loaded {
    let loaded = load_settings(path);
    let settings = loaded.settings.into_codex();
    let speed = settings.has(Widget::Transcript(transcript::Kind::OutputSpeed));
    let git = settings.items().any(|i| matches!(i.widget(), Some(Widget::Git(_))));
    Loaded { settings, invalid: loaded.error.is_some(), speed, git }
}

pub(super) struct Cached<T> {
    path: PathBuf,
    entry: Option<(Result<FileStamp, io::ErrorKind>, T)>,
}

impl<T> Cached<T> {
    pub(super) fn new(path: PathBuf) -> Self {
        Cached { path, entry: None }
    }

    /// 元数据与上次相同时返回缓存，否则用 `load` 重新读取。先取元数据再读取：两者之间文件变化时，
    /// 缓存的是新内容、记下的是旧元数据，下次读取会再加载一次，不会沿用过期内容
    pub(super) fn get(&mut self, load: impl FnOnce(&Path) -> T) -> &T {
        let stamp = fs::metadata(&self.path).map(|m| FileStamp::of(&m)).map_err(|e| e.kind());
        if self.entry.as_ref().is_none_or(|(cached, _)| *cached != stamp) {
            self.entry = Some((stamp, load(&self.path)));
        }
        &self.entry.as_ref().expect("刚填入").1
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, SystemTime};

    use super::*;

    #[test]
    fn reloads_only_when_metadata_changes() {
        let dir = crate::testing::TempDir::new("codex-config");
        let path = dir.join("settings.json");
        let mut cache = Cached::new(path.clone());
        let loads = Cell::new(0);
        let read = |cache: &mut Cached<String>| {
            cache
                .get(|p| {
                    loads.set(loads.get() + 1);
                    fs::read_to_string(p).unwrap_or_else(|e| format!("{:?}", e.kind()))
                })
                .clone()
        };
        // 文件不存在也缓存
        assert_eq!(read(&mut cache), "NotFound");
        assert_eq!(read(&mut cache), "NotFound");
        assert_eq!(loads.get(), 1);
        fs::write(&path, "a").unwrap();
        assert_eq!(read(&mut cache), "a");
        assert_eq!(read(&mut cache), "a");
        assert_eq!(loads.get(), 2);
        // 大小不变、修改时间变化
        let file = fs::File::options().write(true).open(&path).unwrap();
        fs::write(&path, "b").unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60)).unwrap();
        assert_eq!(read(&mut cache), "b");
        assert_eq!(loads.get(), 3);
        // 换成另一个文件（inode 不同），大小与修改时间相同
        let other = dir.join("other.json");
        fs::write(&other, "c").unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::File::options().write(true).open(&other).unwrap().set_modified(modified).unwrap();
        fs::rename(&other, &path).unwrap();
        assert_eq!(read(&mut cache), "c");
        assert_eq!(loads.get(), 4);
        fs::remove_file(&path).unwrap();
        assert_eq!(read(&mut cache), "NotFound");
        assert_eq!(read(&mut cache), "NotFound");
        assert_eq!(loads.get(), 5);
    }
}
