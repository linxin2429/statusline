use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

const O200K_VOCAB: &str = "encodings/fb374d419588a4632f3f557e76b4b70aebbca790";
const O200K_SHA256: &str = "446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let manifest =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("缺少 CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("缺少 OUT_DIR"));
    o200k_tables(&manifest, &out);
}

// 把 tiktoken 词表转换为按 token 字节序排序的三段表：拼接字节、起始偏移（N+1 项）、rank，
// 偏移和 rank 均为 u32 LE。运行时二分查找，表直接嵌入只读段。
fn o200k_tables(manifest: &Path, out: &Path) {
    let path = manifest.join(O200K_VOCAB);
    println!("cargo:rerun-if-changed={}", path.display());
    let data = fs::read(&path).unwrap_or_else(|err| panic!("读取 {} 失败：{err}", path.display()));
    let digest: String = Sha256::digest(&data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(digest, O200K_SHA256, "{} 的 SHA-256 不符", path.display());

    let text = std::str::from_utf8(&data).expect("词表不是 UTF-8");
    let mut entries: Vec<(Vec<u8>, u32)> = text
        .lines()
        .enumerate()
        .map(|(line, row)| {
            let (token, rank) = row
                .split_once(' ')
                .unwrap_or_else(|| panic!("词表第 {} 行格式错误", line + 1));
            let token = STANDARD
                .decode(token)
                .unwrap_or_else(|err| panic!("词表第 {} 行 base64 无效：{err}", line + 1));
            let rank = rank
                .parse::<u32>()
                .unwrap_or_else(|err| panic!("词表第 {} 行 rank 无效：{err}", line + 1));
            (token, rank)
        })
        .collect();

    let mut ranks: Vec<u32> = entries.iter().map(|(_, rank)| *rank).collect();
    ranks.sort_unstable();
    for (expected, rank) in ranks.iter().enumerate() {
        assert_eq!(*rank as usize, expected, "词表 rank 不是 0..N 连续");
    }

    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for pair in entries.windows(2) {
        assert_ne!(pair[0].0, pair[1].0, "词表含重复 token");
    }

    let mut bytes = Vec::new();
    let mut offsets = Vec::with_capacity((entries.len() + 1) * 4);
    let mut sorted_ranks = Vec::with_capacity(entries.len() * 4);
    for (token, rank) in &entries {
        offsets.extend_from_slice(&u32::try_from(bytes.len()).expect("词表过大").to_le_bytes());
        bytes.extend_from_slice(token);
        sorted_ranks.extend_from_slice(&rank.to_le_bytes());
    }
    offsets.extend_from_slice(&u32::try_from(bytes.len()).expect("词表过大").to_le_bytes());

    for (name, content) in [
        ("o200k_bytes.bin", &bytes),
        ("o200k_offsets.bin", &offsets),
        ("o200k_ranks.bin", &sorted_ranks),
    ] {
        let target = out.join(name);
        fs::write(&target, content)
            .unwrap_or_else(|err| panic!("写入 {} 失败：{err}", target.display()));
    }
}
