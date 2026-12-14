// 终端宽度：CCSTATUSLINE_WIDTH，其次沿进程链向上（最多 8 层）找到第一个有控制终端的祖先并用 TIOCGWINSZ 读列数，
// 最后是 COLUMNS。只读 /proc 与 ioctl，不启动子进程。

use super::fmt;
use crate::sys;
use std::fs;

fn positive_env(name: &str) -> Option<i64> {
    let raw = std::env::var_os(name)?;
    fmt::parse_int(&raw.to_string_lossy()).filter(|w| *w > 0)
}

struct ProcStat {
    ppid: i64,
    tty_nr: u64,
}

fn read_stat(pid: i64) -> Option<ProcStat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm 字段可能含空格和括号，取最后一个 ')' 之后的字段
    let rest = &text[text.rfind(')')? + 1..];
    let mut fields = rest.split_ascii_whitespace();
    let _state = fields.next()?;
    let ppid = fields.next()?.parse().ok()?;
    let _pgrp = fields.next()?;
    let _session = fields.next()?;
    let tty_nr = fields.next()?.parse().ok()?;
    Some(ProcStat { ppid, tty_nr })
}

/// 控制终端的设备文件
fn tty_device(tty_nr: u64) -> Option<String> {
    if tty_nr == 0 {
        return None;
    }
    let major = (tty_nr >> 8) & 0xfff;
    let minor = (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00);
    if (136..=143).contains(&major) {
        return Some(format!("/dev/pts/{}", (major - 136) * 256 + minor));
    }
    // 其他终端按设备号在 /dev 下查找字符设备
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let rdev = libc::makedev(major as u32, minor as u32);
    for entry in fs::read_dir("/dev").ok()?.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.file_type().is_char_device() && meta.rdev() == rdev {
            return Some(entry.path().to_string_lossy().into_owned());
        }
    }
    None
}

/// 每次渲染探测一次；探测不到时为 None（不截断、flex 按无宽度处理）
pub fn detect_width() -> Option<i64> {
    if let Some(w) = positive_env("CCSTATUSLINE_WIDTH") {
        return Some(w);
    }
    if let Some(mut stat) = read_stat(std::process::id() as i64) {
        for _ in 0..8 {
            if stat.ppid <= 0 {
                break;
            }
            let Some(parent) = read_stat(stat.ppid) else { break };
            if let Some(device) = tty_device(parent.tty_nr)
                && let Some(cols) = sys::tty_columns(&device)
            {
                return Some(cols as i64);
            }
            stat = parent;
        }
    }
    positive_env("COLUMNS")
}
